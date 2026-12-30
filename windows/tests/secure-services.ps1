# CI: the services of secure screens (glide-secure.exe, docs/design/SECURE_DESKTOP.md) on a real
# Windows, and what other programs on the PC can do to them. Nothing of this is in a release yet.
#
# For a throwaway Windows machine, run as administrator in the session at its screen: it installs
# services, adds a user, signs it in to a second session, changes policies, shows administrator prompts and
# locks the screen at the end.
#
#   secure-services.ps1 -Dir folder\with\glide-secure.exe\and\secure-probe.exe
#
# With -Part 1 it ends before the lock screen, and with -Part 2 it does only that. CI runs them on two machines at once.
# Without it, all of them run on this one.
param([Parameter(Mandatory)][string]$Dir, [ValidateSet(1, 2)][int]$Part, [switch]$GoOn)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$from = (Resolve-Path $Dir).Path
$program = "$env:ProgramFiles\Glide Secure"
$data = "$program\Data"
$work = 'C:\secure-probe'
$pipeA = '\\.\pipe\GlideSecureBroker'
$pipeB = '\\.\pipe\GlideSecureService'
$pipeC = '\\.\pipe\GlideSecureSetup'
$begin = Get-Date
$problems = [Collections.Generic.List[string]]::new()
# So many checks run at least, also those that say SKIP. Whoever adds one counts it here. The first one is in both parts.
$least = @{ 0 = 352; 1 = 271; 2 = 82 }[$Part]
$checks = [Collections.Generic.List[string]]::new()
# The programs that the test has started.
$probes = [Collections.Generic.List[object]]::new()
function Check([string]$What, $Good, $Detail = '') {
    $Good = [bool]$Good
    $checks.Add($What)
    "$(if ($Good) { 'ok  ' } else { 'FAIL' }) $What$(if ($Detail) { ": $(@($Detail) -join ' | ')" })"
    if (-not $Good) { $problems.Add($What) }
}
# It has to be one that Glide made, and at most as large as Windows' own. GitHub's machines with Server 2025 have none at
# all, which proves nothing. Server 2022 has one, so CI runs there too.
$skipped = [Collections.Generic.List[string]]::new()
function Check-Pointer([string]$What, $Lines) {
    if ($Lines -match '^the pointer: 0 wide' -and [Environment]::OSVersion.Version.Build -gt 20348) { "SKIP ${What}: this machine has no pointer"; $skipped.Add($What); $checks.Add($What) }
    else { Check $What ($Lines -match '^the pointer: [1-9]\d? wide, another one') $Lines }
}
# These machines are sometimes very slow: an administrator prompt once took 25 seconds. So whatever depends on Windows may take
# a minute. A shorter time, where one is given, is a limit for Glide itself.
function Wait-For([scriptblock]$What, [int]$Seconds = 60) {
    # Not by the PC's clock: a check below sets that back.
    $end = [Diagnostics.Stopwatch]::GetTimestamp() + $Seconds * [Diagnostics.Stopwatch]::Frequency
    while (-not (& $What)) { if ([Diagnostics.Stopwatch]::GetTimestamp() -gt $end) { return $false }; Start-Sleep -Milliseconds 200 }
    $true
}
# What the next check starts from. If that doesn't come, the check would say nothing about Glide: so it ends here, with
# what the last programs said. With -GoOn it is only one more problem, to see all of them in one run.
function Wait-Until([scriptblock]$What, [int]$Seconds = 60) {
    if (Wait-For $What $Seconds) { return }
    $ran = "line $((Get-PSCallStack)[1].ScriptLineNumber): waited $Seconds s in vain for {$What}"
    # Not as output: that would be part of what a function gives.
    Write-Host "FAIL $ran"
    foreach ($one in $probes | Select-Object -Last 3) { Write-Host "     $($one.Name): $((Peek-Probe $one) -join ' | ')" }
    if (-not $GoOn) { throw $ran }
    $problems.Add($ran)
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
Add-LocalGroupMember -Group 'Remote Desktop Users' -Member glidetest
$user = [pscredential]::new('glidetest', $password)
# Somebody else, who comes later.
New-LocalUser glideother -Password $password | Out-Null
Add-LocalGroupMember -Group Users -Member glideother
Add-LocalGroupMember -Group 'Remote Desktop Users' -Member glideother
$userSid = (Get-LocalUser glidetest).SID.Value

# As the MSI will set them up.
# The service's own event log: only SYSTEM writes there, only administrators may read it and clear it.
$log = 'HKLM:\SYSTEM\CurrentControlSet\Services\EventLog\Glide Secure'
New-Item $log -Force | Out-Null
New-Item "$log\GlideSecure" -Force | Out-Null
# On purpose too late: Windows has noticed the log by now, and never uses this rule. The service has to set it itself.
Start-Sleep 2
Set-ItemProperty $log CustomSD 'O:BAG:SYD:P(A;;0xf0007;;;SY)(A;;0x5;;;BA)'
sc.exe create GlideSecure binPath= "`"$program\glide-secure.exe`" --service" start= demand depend= EventLog | Out-Null
sc.exe sidtype GlideSecure unrestricted | Out-Null
# The last two are for the programs that it starts in the user's session.
sc.exe privs GlideSecure SeTcbPrivilege/SeChangeNotifyPrivilege/SeAssignPrimaryTokenPrivilege/SeIncreaseQuotaPrivilege | Out-Null
sc.exe create GlideSecureBroker binPath= "`"$program\glide-secure.exe`" --broker" obj= 'NT SERVICE\GlideSecureBroker' start= demand depend= GlideSecure | Out-Null
sc.exe sidtype GlideSecureBroker restricted | Out-Null
sc.exe privs GlideSecureBroker SeChangeNotifyPrivilege | Out-Null
foreach ($s in 'GlideSecure', 'GlideSecureBroker') {
    sc.exe failure $s reset= 86400 actions= restart/1000/restart/1000/restart/1000 | Out-Null
    sc.exe failureflag $s 1 | Out-Null
}

# Signs the test user in, in a session of its own beside the one at the screen: by Remote Desktop from this PC
# to itself. Once more, if it is signed in and Windows allows two sessions.
function Start-Session([string]$Name = 'glidetest') {
    $had = (Get-UserSessions $Name).Count
    $t = 'HKLM:\SYSTEM\CurrentControlSet\Control\Terminal Server'
    Set-ItemProperty $t fDenyTSConnections 0
    Set-ItemProperty "$t\WinStations\RDP-Tcp" UserAuthentication 0
    # This PC's own certificate is one that nobody vouches for, and nobody is here to answer the question.
    New-Item 'HKCU:\Software\Microsoft\Terminal Server Client' -Force | Out-Null
    Set-ItemProperty 'HKCU:\Software\Microsoft\Terminal Server Client' AuthenticationLevelOverride 0 -Type DWord
    cmdkey.exe /generic:TERMSRV/127.0.0.2 /user:"$env:COMPUTERNAME\$Name" /pass:$secret | Out-Null
    Start-Process mstsc.exe -ArgumentList '/v:127.0.0.2', '/w:800', '/h:600'
    # The first time Windows also makes the user's folders. On a busy PC that alone took more than 90 seconds.
    if (-not (Wait-For { (Get-UserSessions $Name).Count -gt $had } 180)) { query.exe session; throw "no session for $Name" }
    cmdkey.exe /delete:TERMSRV/127.0.0.2 | Out-Null
}
function Get-UserSessions([string]$Name = 'glidetest') { , @([regex]::Matches((query.exe session) -join "`n", "$Name\s+(\d+)\s+Active") | ForEach-Object { [int]$_.Groups[1].Value }) }
function Get-UserSession { (Get-UserSessions)[0] }

# In the test user's session. Right after a sign-in Windows sometimes drops the request to start a task (2 of 80 times): its
# result stays 0x41303, "has not run". That says nothing about Glide, so it mustn't look like an answer of the probe.
function Start-There([string[]]$Do) {
    foreach ($try in 1..4) {
        $task = [guid]::NewGuid().ToString('N')
        $out = "$work\$task.txt"
        $a = New-ScheduledTaskAction -Execute "$work\secure-probe.exe" -Argument ((@($out) + @($Do | ForEach-Object { "`"$_`"" })) -join ' ') -WorkingDirectory $work
        Register-ScheduledTask $task -Action $a -Principal (New-ScheduledTaskPrincipal -UserId glidetest -LogonType Interactive) | Out-Null
        Start-ScheduledTask $task
        # Its process, or None if it is over already.
        $found = @{ P = $null }
        $started = Wait-For {
            # The file first: one that starts between the two looks would seem to be over.
            $wrote = (Test-Path $out) -and (Get-Item $out).Length
            $found.P = Get-Process secure-probe -ErrorAction SilentlyContinue | Where-Object { Get-CimInstance Win32_Process -Filter "ProcessId=$($_.Id)" | Where-Object CommandLine -match $task } | Select-Object -First 1
            $found.P -or $wrote
        } 15
        $result = '0x{0:x}' -f (Get-ScheduledTaskInfo $task).LastTaskResult
        # One that is still to come doesn't start any more then.
        Unregister-ScheduledTask $task -Confirm:$false
        if ($started) {
            $p = $found.P
            if (-not $p) { $p = [pscustomobject]@{ HasExited = $true }; $p | Add-Member ScriptMethod WaitForExit { $true }; $p | Add-Member ScriptMethod Kill { } }
            return [pscustomobject]@{ Process = $p; Out = $out }
        }
        Write-Host "Windows didn't start '$Do' in the test user's session: $result"
    }
    throw "Windows doesn't start programs in the test user's session: $result"
}
# Starts the probe; Read-Probe waits for it. Its lines are always an array, also a single one (`,`).
#   admin   the account at the screen, in its session
#   there   the test user, in its own session
#   user    the test user's account, but in the session at the screen
function Start-Probe([string]$As, [string[]]$Do) {
    if ($As -eq 'there') { return Start-There $Do }
    $out = "$work\$([guid]::NewGuid().ToString('N')).txt"
    $a = @{ FilePath = "$work\secure-probe.exe"; ArgumentList = @($out) + @($Do | ForEach-Object { "`"$_`"" }); WorkingDirectory = $work; PassThru = $true }
    if ($As -eq 'user') { $a.Credential = $user }
    $new = [pscustomobject]@{ Process = Start-Process @a; Out = $out; Name = "$As $Do" }
    $probes.Add($new)
    $new
}
function Read-Probe($P, [int]$Seconds = 40) {
    if (-not $P.Process.WaitForExit($Seconds * 1000)) { $P.Process.Kill(); return , (@('hung') + (Peek-Probe $P)) }
    $lines = Peek-Probe $P
    if (-not $lines.Count -or $lines[-1] -ne 'done') { return , (@('failed') + $lines) }
    , @($lines | Select-Object -SkipLast 1)
}
function Probe([string]$As, [string[]]$Do) {
    $one = Start-Probe $As $Do
    $null = $probes.Remove($one)
    Read-Probe $one
}
# While the probe still writes.
function Peek-Probe($P) {
    if (-not (Test-Path $P.Out)) { return , @() }
    $f = [IO.File]::Open($P.Out, 'Open', 'Read', 'ReadWrite,Delete')
    try { , @([IO.StreamReader]::new($f).ReadToEnd() -split "`n" | Where-Object { $_ }) } finally { $f.Dispose() }
}
# The broker answers, so it has the service's word on who is signed in.
function Test-Up { (Get-Service GlideSecure).Status -eq 'Running' -and (Get-Service GlideSecureBroker).Status -eq 'Running' -and (Probe admin 'status')[0] -like 'list:*' }
function Start-Both { Start-Service GlideSecureBroker; if (-not (Wait-For { Test-Up })) { Show-Log; throw 'the services are not up' } }
function Stop-Both { Stop-Service GlideSecure -Force; if (-not (Wait-For { (Get-Service GlideSecure).Status -eq 'Stopped' -and (Get-Service GlideSecureBroker).Status -eq 'Stopped' })) { throw 'the services do not stop' } }
function Get-Log { @(Get-WinEvent -FilterHashtable @{ LogName = 'Application', 'Glide Secure'; StartTime = $begin } -ErrorAction SilentlyContinue | Where-Object ProviderName -like 'GlideSecure*' | Sort-Object TimeCreated | ForEach-Object { "$($_.TimeCreated.ToString('HH:mm:ss')) $($_.ProviderName): $($_.Properties[0].Value)" }) }
function Show-Log { '--- event log'; Get-Log; sc.exe query GlideSecure; sc.exe query GlideSecureBroker }
# The probe as SYSTEM.
function Probe-System([string]$Do) {
    $out = "$work\at-the-pc.txt"
    Remove-Item $out -ErrorAction SilentlyContinue
    $a = New-ScheduledTaskAction -Execute "$work\secure-probe.exe" -Argument "$out $Do"
    Register-ScheduledTask glidehere -Action $a -Principal (New-ScheduledTaskPrincipal -UserId SYSTEM -LogonType ServiceAccount -RunLevel Highest) | Out-Null
    Start-ScheduledTask glidehere
    Wait-Until { (Test-Path $out) -and (Get-Content $out) -contains 'done' }
    Unregister-ScheduledTask glidehere -Confirm:$false
    , @(Get-Content $out)
}
# Keys at the lock screen, as from the PC's own keyboard. `$ is Enter, ~ is Esc.
function Type-AtThePc([string]$Text) {
    $r = Probe-System "at-the-pc $((Get-Process -Id $PID).SessionId) $Text"
    Check 'keys are pressed at the PC' ($r -contains 'typed: 0') $r
}
# A process that hangs.
Add-Type -Namespace Win -Name Nt -MemberDefinition @'
[DllImport("kernel32.dll", SetLastError = true)] public static extern IntPtr OpenProcess(uint access, bool inherit, int pid);
[DllImport("ntdll.dll")] public static extern int NtSuspendProcess(IntPtr process);
[DllImport("ntdll.dll")] public static extern int NtResumeProcess(IntPtr process);
[DllImport("user32.dll")] static extern short GetKeyState(int key);
[DllImport("user32.dll")] static extern void keybd_event(byte key, byte scan, uint flags, IntPtr extra);
// A new thread: an old one can still have the state from before the keys on another desktop.
public static bool CapsLock() { bool on = false; var t = new System.Threading.Thread(() => on = (GetKeyState(0x14) & 1) != 0); t.Start(); t.Join(); return on; }
public static void PressCapsLock() { keybd_event(0x14, 0x3A, 0, IntPtr.Zero); keybd_event(0x14, 0x3A, 2, IntPtr.Zero); }
'@
[Diagnostics.Process]::EnterDebugMode()
function Suspend-It([int]$Id) {
    $h = [Win.Nt]::OpenProcess(0x800, $false, $Id)
    if ($h -eq [IntPtr]::Zero -or [Win.Nt]::NtSuspendProcess($h) -ne 0) { throw "can't suspend $Id" }
    $h
}
function Resume-It($Handle) { if ([Win.Nt]::NtResumeProcess($Handle) -ne 0) { throw "can't resume it" } }
# Not from WMI: that asks the service itself, which takes minutes while a service hangs.
# What the service started in the user's session.
function Get-Helper { , @(Get-Process glide-secure -ErrorAction SilentlyContinue | Where-Object SessionId -ne 0) }
function Get-ServicePid([string]$Name) { [int][regex]::Match((sc.exe queryex $Name) -join "`n", 'PID\s+: (\d+)').Groups[1].Value }

try {
    "runner: $(whoami), session $((Get-Process -Id $PID).SessionId)"; query.exe session
    $names = (Probe admin 'names') -split ' '
    $admin = $names[2]
    $sid = [regex]::Match((sc.exe showsid GlideSecureBroker) -join "`n", 'S-1-5-80-[\d-]+').Value
    Check "the broker's SID" ($sid -eq $names[0]) $sid
    # For both parts.
    $one, $two, $three, $four, $five = 1..5 | ForEach-Object { (Probe admin 'public', "$_")[0] }
    $line = { param($key, $sid, $n) @{ key = $key; account = $sid; name = "Mac $n"; prompts = $true; lock = $true; last_used = 0 } }
    $uac = 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System'
    New-Item -ItemType Directory "$work\pics\setup" | Out-Null
    $answers = "$work\pics\setup"

    if ($Part -ne 2) { # up to the lock screen, not indented

    # ---- what a crash leaves behind ----

    # Windows is told to keep everything of a program that crashes. The services' programs hold a password for moments.
    $wer = 'HKLM:\SOFTWARE\Microsoft\Windows\Windows Error Reporting'
    $dumps = "$work\dumps"
    New-Item "$wer\LocalDumps\secure-probe.exe" -Force | Out-Null
    New-ItemProperty "$wer\LocalDumps\secure-probe.exe" DumpFolder -PropertyType ExpandString -Value $dumps -Force | Out-Null
    New-ItemProperty "$wer\LocalDumps\secure-probe.exe" DumpType -PropertyType DWord -Value 2 -Force | Out-Null
    # Ours first. Windows can take long to write a file: once it has written the later ones, ours would be there too.
    # Now and then it writes none at all, which says nothing about ours: then all of them crash once more.
    # On GitHub the files are there within 4 seconds, or a round has none after 60: so rather more rounds than long ones.
    $left = { param($Id) @(Get-ChildItem $dumps -Filter "*.$Id.dmp" -ErrorAction SilentlyContinue | ForEach-Object { "$($_.Name): $($_.Length) bytes" }) }
    $all = @()
    foreach ($round in 1..8) {
        $crashes = foreach ($whose in 'ours', 'any') {
            foreach ($how in 'read', 'abort') {
                $p = Start-Process "$work\secure-probe.exe" -ArgumentList "$work\crash.txt", 'crash', $how, $whose -PassThru
                $null = $p.WaitForExit(60000)
                @{ How = $how; Whose = $whose; Id = $p.Id }
            }
        }
        $all += $crashes | Where-Object Whose -eq 'ours'
        $none = { @($crashes | Where-Object { $_.Whose -eq 'any' -and -not @(& $left $_.Id).Count }) }
        if (Wait-For { -not @(& $none).Count } 30) { break }
        "note: Windows wrote no file for a crash (round ${round}: $((& $none).How -join ', '))"
    }
    $crashes = $all + @($crashes | Where-Object Whose -eq 'any')
    foreach ($c in $crashes) {
        $files = @(& $left $c.Id)
        Check "a crash ($($c.How)) of $(if ($c.Whose -eq 'any') { 'any program leaves its memory in a file' } else { 'one like the services leaves nothing' })" (($files.Count -gt 0) -eq ($c.Whose -eq 'any')) $files
    }
    Remove-Item "$wer\LocalDumps\secure-probe.exe"
    $r = Probe admin 'line'
    Check 'the sentence about who controls the screen fits, whatever the name and the display' ($r.Count -eq 48 -and @($r -like 'fits *').Count -eq 48) $r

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
    Check 'rights of the service' ($r[0] -eq 'account S-1-5-18' -and (($r[1] -split ' ' | Select-Object -Skip 1 | Sort-Object) -join ' ') -eq 'SeAssignPrimaryTokenPrivilege SeChangeNotifyPrivilege SeIncreaseQuotaPrivilege SeTcbPrivilege') $r
    $have = (Get-Acl 'HKLM:\SOFTWARE\Glide Secure\Again').Sddl
    Check 'only SYSTEM and administrators read what the service has to lock again' ($have -match 'D:P(AI)?\(A;;KA;;;SY\)\(A;;KA;;;BA\)$') $have
    foreach ($s in 'GlideSecure', 'GlideSecureBroker') {
        $r = Probe user 'process', (Get-ServicePid $s)
        Check "a user and the process of $s" ($r.Count -eq 6 -and -not ($r -match 'allowed')) $r
    }
    foreach ($c in 'stop GlideSecure', 'stop GlideSecureBroker', 'config GlideSecure start= disabled', 'config GlideSecureBroker obj= LocalSystem', 'delete GlideSecure') {
        $o = "$work\sc.txt"
        $p = Start-Process cmd.exe -ArgumentList "/c sc.exe $c > $o 2>&1" -Credential $user -WorkingDirectory $work -PassThru
        $null = $p.WaitForExit(60000)
        $r = @(Get-Content $o | Where-Object { $_ }); Remove-Item $o
        Check "a user: sc $c" ($r -match 'FAILED 5:') $r
    }
    # The log that says who used the lock screen: nobody but SYSTEM adds a line to it.
    foreach ($as in 'user', 'admin') { Check "false lines in the event log as $as" ((Probe $as 'log')[0] -eq 'the service: refused 0x80070005') (Probe $as 'log') }
    # Nor does a standard user read who was there and when.
    $o = "$work\log.txt"
    $p = Start-Process cmd.exe -ArgumentList "/c wevtutil.exe qe `"Glide Secure`" /c:1 > $o 2>&1" -Credential $user -WorkingDirectory $work -PassThru
    $null = $p.Handle
    $null = $p.WaitForExit(60000)
    $r = @(Get-Content $o | Where-Object { $_ }); Remove-Item $o
    # The log is empty here, so an answer without any text would mean that the user may read it.
    Check "a user can't read the event log" ($p.ExitCode -eq 5 -and $r -match 'Access is denied') (@("code $($p.ExitCode)") + $r)
    wevtutil.exe qe 'Glide Secure' /c:1 | Out-Null
    Check 'an administrator can' ($LASTEXITCODE -eq 0)
    Check 'both still run' (Test-Up)

    # ---- pipes: who gets in ----

    # Who can open which of the broker's pipes, as numbers.
    function Get-Places([string]$As) { , @((Probe $As 'places') | Where-Object { $_ -match 'allowed' } | ForEach-Object { [int]($_ -replace ':.*') }) }
    $r = Probe user 'places'
    Check 'nobody else is signed in: no pipe lets the account in' ($r.Count -eq 16 -and @($r -match 'refused 0x80070005').Count -eq 16) $r
    Start-Session
    $there = Get-UserSession
    "the user's session: $there"
    # First without a program in that session: the pipe is for the account, wherever it asks.
    $t = [Diagnostics.Stopwatch]::StartNew()
    $good = Wait-For { (Get-Places user).Count -eq 1 }
    Check 'signing in opens a pipe' $good "$($t.ElapsedMilliseconds) ms"
    $mine, $its = (Get-Places admin), (Get-Places there)
    Check 'each account has one, and not the same' ($mine.Count -eq 1 -and $its.Count -eq 1 -and $mine[0] -ne $its[0]) "$mine", "$its"
    $r = Probe user 'status'
    # The pipe opens for the account, and then the broker sees the session. The program can notice that when it
    # looks who owns the pipe, or later.
    Check "the right account in somebody else's session" ("$(Get-Places user)" -eq "$its" -and "$r" -eq 'the broker has no pipe for this account') $r
    $r = Probe there 'open', "$pipeA$($its[0])"
    Check 'a user at pipe A: a client and no more' ($r[0] -eq 'client: allowed' -and @($r -match '^(change access|take): refused 0x80070005').Count -eq 2) $r
    # The right to create an instance is part of what `generic` got, but Windows gives that to every client
    # and asks the list again when someone creates one. The same pipe with and without that right shows it.
    foreach ($t in @{ Rights = '0x12019b'; Says = 'refused*0x80070005*' }, @{ Rights = '0x12019f'; Says = 'created' }) {
        $p = "\\.\pipe\GlideTest$($t.Rights)"
        $s = Start-Probe admin 'serve', $p, '100', "D:P(A;;GA;;;BA)(A;;$($t.Rights);;;IU)S:(ML;;NW;;;ME)"
        Wait-Until { (Peek-Probe $s) -contains 'created' }
        $r = Probe user 'serve', $p, '1'
        Check "a user as another server, with $($t.Rights)" ($r[0] -like $t.Says -and -not $s.Process.HasExited) $r
        $s.Process.Kill()
    }
    foreach ($who in 'user', 'admin') {
        $r = Probe $who 'open', $pipeB
        Check "$who at pipe B: nothing" ($r.Count -eq 6 -and -not ($r -match 'allowed')) $r
        foreach ($p in "$pipeA$($its[0])", "${pipeA}16", $pipeB) {
            $r = Probe $who 'serve', $p, '1'
            Check "$who can't serve $p" ($r[0] -like 'refused*') $r
        }
    }
    # The set-up window's pipe.
    foreach ($who in 'user', 'there') {
        $r = Probe $who 'open', $pipeC
        Check "$who at pipe C: nothing" ($r.Count -eq 6 -and -not ($r -match 'allowed')) $r
    }
    foreach ($who in 'user', 'admin') {
        $r = Probe $who 'serve', $pipeC, '1'
        Check "$who can't serve pipe C" ($r[0] -like 'refused*') $r
    }
    $r = Probe there 'open-own', $env:COMPUTERNAME
    Check 'pipe A over the network' (-not ($r -match 'allowed')) $r
    $r = Probe there 'anonymous'
    Check 'a client that hides who it is' ($r -contains 'disconnected') $r
    $r = Probe there 'junk'
    Check 'more bytes than a viewer sends' ($r -contains 'sent less than 1 MB') $r
    $c = Start-Probe there 'crowd', '300'
    Wait-Until { (Peek-Probe $c) -match 'open later' }
    # It still holds its ends of all 300: that mustn't keep anyone else out.
    $r = Probe admin 'status'
    Check 'other programs still get in' ($r[0] -eq 'list: ') $r
    $r = Read-Probe $c
    Check 'connections that say nothing' ($r[0] -eq 'connected: 300' -and $r[1] -eq 'open: 4' -and $r[2] -eq 'open later: 0') $r
    # Without a pause, at every pipe. Once alone, to compare.
    $alone = Probe admin 'again', '5'
    # Until the other one is done, however slow the machine is.
    $f = Start-Probe there 'flood', "$work\flooded"
    Wait-Until { (Peek-Probe $f) -contains 'flooding' }
    $r = Probe admin 'again', '8'
    $still = -not $f.Process.HasExited
    New-Item "$work\flooded" | Out-Null
    $f = Read-Probe $f
    $slow = [int][regex]::Match($r[0], 'longest (\d+) ms').Groups[1].Value
    Check "another session that connects without a pause doesn't keep this one out" ($still -and [int]($f[-1] -replace '\D') -gt 100 -and $r[0] -match 'failed 0,' -and $slow -lt 2000) "alone: $alone", "with it: $r", $f[-1]

    # ---- the list ----

    $r = Probe there 'status'
    Check 'an empty list' ($r[0] -eq 'list: ') $r
    Stop-Both
    $list = @{ version = 1; viewers = @((& $line $one $admin 1), (& $line $two $userSid 2), (& $line $three $admin 3), (& $line $four $admin 4), (& $line $five $admin 5)) } | ConvertTo-Json -Depth 4
    # Written by an administrator, so that is the owner: neither side takes it.
    [IO.File]::WriteAllText("$data\viewers.json", $list)
    Start-Service GlideSecure -ErrorAction SilentlyContinue
    Check 'a list that SYSTEM does not own' (Wait-For { (Get-Log) -match 'viewers.json: it belongs to' })
    icacls "$data\viewers.json" /setowner '*S-1-5-18' | Out-Null
    Start-Both
    $r = Probe there 'status'
    Check "a user sees its own account's viewers" ($r[0] -eq "list: Mac 2 $two") $r
    $r = Probe admin 'status'
    Check "an administrator sees its own account's viewers" ($r[0] -eq "list: Mac 1 $one, Mac 3 $three, Mac 4 $four, Mac 5 $five") $r

    # ---- viewers ----

    $r = Probe admin 'viewer', '1', '3'
    Check 'the desktop, after it was unknown' (($r -match 'screen').Count -eq 2 -and $r[0] -match 'screen Other None None' -and $r[1] -match 'screen Desktop Control None') $r
    $r = Probe there 'viewer', '2', '3'
    Check "allowed, but its session isn't at the screen" (($r -match 'screen').Count -eq 2 -and $r[0] -match 'screen Other None None' -and $r[1] -match 'screen OtherSession None None') $r
    $r = Probe there 'viewer', '1', '3'
    Check 'allowed for another account' ($r[0] -match 'AuthResult\(1\)' -and -not ($r -match 'screen')) $r
    $r = Probe admin 'viewer', '9', '3'
    Check 'allowed for nobody' ($r[0] -match 'AuthResult\(1\)' -and -not ($r -match 'screen')) $r
    $last = (Get-Content "$data\viewers.json" -Raw | ConvertFrom-Json).viewers
    Check 'last use is written' ($last[0].last_used -gt 0 -and $last[1].last_used -eq 0 -and $last[2].last_used -eq 0) $last.last_used

    # ---- administrator prompts, on Windows' protected desktop and on the normal one ----

    Get-ItemProperty $uac | Select-Object EnableLUA, ConsentPromptBehaviorUser, PromptOnSecureDesktop | Format-List
    foreach ($secure in 1, 0) {
        Set-ItemProperty $uac PromptOnSecureDesktop $secure
        $v = Start-Probe admin 'viewer', '1', '300'
        Check 'desktop before the prompt' (Wait-For { (Peek-Probe $v) -match 'Desktop' })
        $asker = Start-Process powershell.exe -ArgumentList '-NoProfile', '-Command', 'Start-Process cmd.exe -ArgumentList /c,exit -Verb RunAs' -Credential $user -WorkingDirectory $work -PassThru
        Check "a prompt is noticed (protected desktop: $secure)" (Wait-For { (Peek-Probe $v) -match 'screen Prompt (None|Control) None' }) (Peek-Probe $v)
        if ($secure) {
            New-Item 'HKLM:\SOFTWARE\Policies\Glide' -Force | Out-Null
            Set-ItemProperty 'HKLM:\SOFTWARE\Policies\Glide' SecureScreens 0
            Check 'the machine policy forbids' (Wait-For { (Peek-Probe $v) -match 'screen Prompt None Policy' }) (Peek-Probe $v)
            Remove-Item 'HKLM:\SOFTWARE\Policies\Glide'
        }
        if ($secure) {
            $null = Wait-For { (Get-Helper).Count }
            Start-Sleep 3
            $h = Get-Helper
            Check 'one helper, in the session at the screen' ($h.Count -eq 1 -and $h[0].SessionId -eq (Get-Process -Id $PID).SessionId) @($h | ForEach-Object { "$($_.Id) in $($_.SessionId)" })
            Check 'the prompt opens for an allowed viewer, with picture' (Wait-For { ((Peek-Probe $v) -match ' screen ' | Select-Object -Last 1) -match 'screen Prompt Control None' -and (Peek-Probe $v)[-1] -match ' frame ' }) (Peek-Probe $v)
        } else {
            Check 'a prompt on the normal desktop is part of the desktop' ((Wait-For { (Peek-Probe $v)[-1] -match 'screen Desktop' }) -and (Get-Process consent -ErrorAction SilentlyContinue)) (Peek-Probe $v)
        }
        taskkill.exe /f /im consent.exe | Out-Null
        Check 'the desktop is back after the prompt' (Wait-For { (Peek-Probe $v)[-1] -match 'screen Desktop' }) (Peek-Probe $v)
        Check 'and the helper is gone' (Wait-For { -not (Get-Helper).Count } 5)
        $v.Process.Kill(); if (-not $asker.HasExited) { $asker.Kill() }
    }

    # ---- a service that hangs while a prompt opens ----

    $v = Start-Probe admin 'viewer', '1', '300'
    Wait-Until { (Peek-Probe $v) -match 'Desktop' }
    $h = Suspend-It (Get-ServicePid GlideSecure)
    $asker = Start-Process powershell.exe -ArgumentList '-NoProfile', '-Command', 'Start-Process cmd.exe -ArgumentList /c,exit -Verb RunAs' -Credential $user -WorkingDirectory $work -PassThru
    Check 'the desktop it reported last soon counts no more' (Wait-For { (Peek-Probe $v)[-1] -match 'screen Other None None' } 4) (Peek-Probe $v)
    Wait-Until { Get-Process consent -ErrorAction SilentlyContinue }
    Start-Sleep 1
    Check 'nor while the prompt is there' ((Get-Process consent -ErrorAction SilentlyContinue) -and (Peek-Probe $v)[-1] -match 'screen Other None None') (Peek-Probe $v)
    Resume-It $h
    # Not the last line: on the normal desktop the prompt is part of the desktop a moment later.
    Check 'it goes on, and names the prompt' (Wait-For { (Peek-Probe $v) -match 'screen Prompt' }) (Peek-Probe $v)
    taskkill.exe /f /im consent.exe | Out-Null
    Check 'and the desktop after it' (Wait-For { (Peek-Probe $v)[-1] -match 'screen Desktop' }) (Peek-Probe $v)
    $v.Process.Kill(); if (-not $asker.HasExited) { $asker.Kill() }

    # ---- taking viewers off the list ----

    # Also for a new minute: the broker takes ten handshakes a minute from one session.
    Stop-Both; Start-Both
    $r = Probe there 'remove', '1'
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
    Start-Sleep 2
    $still = (Get-Content "$data\viewers.json" -Raw) -match $five
    $f.Dispose()
    Stop-Both
    Check 'it is saved when the service stops' ($still -and (Get-Content "$data\viewers.json" -Raw) -notmatch $five)
    Start-Both
    $v = Start-Probe admin 'viewer', '1', '300'
    Wait-Until { (Peek-Probe $v) -match 'Desktop' }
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

    # Not without a pause: the broker takes ten handshakes a minute from one session.
    function Test-There { foreach ($try in 1..8) { if ((Probe there 'viewer', '2', '1') -match 'screen Other') { return $true }; Start-Sleep 6 }; $false }
    $v = Start-Probe there 'viewer', '2', '300'
    Wait-Until { (Peek-Probe $v) -match 'screen' }
    $before = Get-ServicePid GlideSecure
    taskkill.exe /f /pid (Get-ServicePid GlideSecure) | Out-Null
    $r = Read-Probe $v 5
    Check 'without the service the viewer is disconnected' ($r[-2] -match 'Closed\(Unavailable\)') $r
    Check 'the service comes back' (Wait-For { (Get-ServicePid GlideSecure) -notin 0, $before })
    Start-Sleep 3
    Check 'and the broker finds it' (Test-There)
    $before = Get-ServicePid GlideSecureBroker
    taskkill.exe /f /pid $before | Out-Null
    Check 'the broker comes back' (Wait-For { (Get-ServicePid GlideSecureBroker) -notin 0, $before -and (Test-Up) })
    Check 'and the service takes it' (Test-There)

    # ---- a client keeps its end when the server goes ----

    # It doesn't keep the name of the pipe that way, so the server that starts again gets it.
    foreach ($how in 'killed', 'stopped') {
        $s = Start-Probe there 'hold', '200'
        Wait-Until { (Peek-Probe $s) -contains 'holding' }
        $before = Get-ServicePid GlideSecureBroker
        if ($how -eq 'killed') { taskkill.exe /f /pid $before | Out-Null } else { Stop-Both; Start-Both }
        $back = Wait-For { (Get-ServicePid GlideSecureBroker) -notin 0, $before -and (Test-Up) -and (Probe there 'status')[0] -like 'list:*' }
        Check "the broker was $how while a client holds on, and comes back" ($back -and -not $s.Process.HasExited)
        $s.Process.Kill()
    }
    $h = Suspend-It (Get-ServicePid GlideSecureBroker)
    $before = Get-ServicePid GlideSecure
    taskkill.exe /f /pid $before | Out-Null
    Check 'the service was killed while a broker holds on' ($before -and $LASTEXITCODE -eq 0) $before
    # A new process that stays: one that can't have the name ends at once.
    $back = Wait-For { (Get-ServicePid GlideSecure) -notin 0, $before -and [IO.Directory]::GetFiles('\\.\pipe\') -contains $pipeB }
    $new = Get-ServicePid GlideSecure
    Start-Sleep 2
    Check 'the service comes back while a broker holds on' ($back -and (Get-ServicePid GlideSecure) -eq $new)
    Resume-It $h
    Start-Sleep 3
    Check 'and that broker finds it' (Test-There)

    # ---- the names of the pipes were taken first ----

    Stop-Both
    $s = Start-Probe user 'serve', $pipeB, '200'
    $t = [Diagnostics.Stopwatch]::StartNew()
    Wait-Until { (Peek-Probe $s) -match 'created' }
    Start-Service GlideSecure -ErrorAction SilentlyContinue
    Check "the service doesn't share pipe B" (Wait-For { (Get-Log) -match "GlideSecure: Stopped: can't create" })
    # The broker alone: with the service down it would talk to whoever has the name.
    sc.exe config GlideSecureBroker depend= / | Out-Null
    Start-Service GlideSecureBroker
    Check "the broker doesn't trust a stranger's pipe B" (Wait-For { (Get-Log) -match "GlideSecureBroker: No connection to the service: .* belongs to $userSid" })
    while ($t.Elapsed.TotalSeconds -lt 12) { Start-Sleep -Milliseconds 200 }
    $r = Peek-Probe $s
    Check 'and tells it nothing' (-not ($r -match 'got') -and -not $s.Process.HasExited) $r
    $s.Process.Kill()
    Start-Both
    sc.exe config GlideSecureBroker depend= GlideSecure | Out-Null
    Stop-Both
    $s = Start-Probe user 'serve', "${pipeA}1", '200'
    Wait-Until { (Peek-Probe $s) -match 'created' }
    Start-Service GlideSecureBroker
    Check 'one name of pipe A is taken: the others work' (Wait-For { (Test-Up) -and (Probe there 'status')[0] -like 'list:*' })
    Check 'and the log says so' ((Get-Log) -match "GlideSecureBroker: can't create .*GlideSecureBroker1: .*Another program has this name")
    $said = Peek-Probe $s
    Check 'only the programs that look for the broker came by, and told it nothing' (-not ($said -match 'got')) $said
    $s.Process.Kill()
    Stop-Both
    $s = Start-Probe user 'take-all', '200'
    Wait-Until { (Peek-Probe $s) -contains 'created 16' }
    Start-Service GlideSecureBroker -ErrorAction SilentlyContinue
    Check "all are taken: the broker doesn't share them" (Wait-For { (Get-Log) -match 'GlideSecureBroker: Stopped: other programs have the names' })
    $s.Process.Kill()
    Check 'and serves them when they are free' (Wait-For { Test-Up })
    # Set-up's: the service never shares it, but it tries for ten seconds, as the one before can take a moment to end.
    Stop-Both
    $s = Start-Probe user 'serve', $pipeC, '200'
    Wait-Until { (Peek-Probe $s) -contains 'created' }
    $said = @((Get-Log) -match 'No computer can be allowed').Count
    # The service alone: waiting for the broker as well could take longer than it tries.
    Start-Service GlideSecure
    Start-Sleep 1
    $s.Process.Kill()
    Check 'pipe C was taken for a moment: the service gets it then' (Wait-For { (Probe admin 'open', $pipeC)[0] -eq 'client: allowed' } 8) (Probe admin 'open', $pipeC)
    Check 'and the log says nothing of it' (@((Get-Log) -match 'No computer can be allowed').Count -eq $said) (Get-Log)
    Start-Both

    # ---- what limits the services' rights is gone, as after an update that failed and was undone ----

    $pair = 'GlideSecure', 'GlideSecureBroker'
    $limits = { ($pair | ForEach-Object { "$_ $((sc.exe qsidtype $_) -match 'SERVICE_SID_TYPE:' -replace '.*:\s*') $(((sc.exe qprivs $_) -match 'Se\w+Privilege' -replace '.*:\s*' | ForEach-Object Trim) -join '+') $((sc.exe qfailureflag $_) -match 'FAILURE_ACTIONS_ON' -replace '.*:\s*') $(@((sc.exe qfailure $_) -match 'RESTART -- ').Count)" }) -join '; ' }
    $want = & $limits
    Stop-Both
    foreach ($s in $pair) {
        sc.exe sidtype $s none | Out-Null
        sc.exe failureflag $s 0 | Out-Null
        sc.exe failure $s reset= 0 actions= '' | Out-Null
        # Not in the registry: Windows wouldn't start it any more.
        sc.exe privs $s '' | Out-Null
    }
    $lost = & $limits
    Check 'the limits of the rights are gone' ($lost -match 'GlideSecure NONE  FALSE 0; GlideSecureBroker NONE  FALSE 0') $lost
    # The first process of each ends again, so this can fail.
    Start-Service GlideSecureBroker -ErrorAction SilentlyContinue
    Check 'the service sets them again, and both work' (Wait-For { (& $limits) -eq $want -and (Test-Up) }) (& $limits)
    $now = $pair | ForEach-Object { Get-ServicePid $_ }
    Start-Sleep 4
    Check 'the processes that have them stay' (-not (Compare-Object $now ($pair | ForEach-Object { Get-ServicePid $_ })) -and (Test-Up)) $now
    $r = Probe admin 'token', (Get-ServicePid GlideSecureBroker)
    Check 'and the broker has no others' ($r[1] -eq 'privileges SeChangeNotifyPrivilege' -and $r[2] -match '^restricting SIDs [1-9]') $r
    Check 'and the log says why they started again' ((Get-Log) -match 'GlideSecure: Stopped: Windows had lost what limits its rights') (Get-Log)

    # ---- set-up opens before the broker has found the service ----

    foreach ($comes in $true, $false) {
        Stop-Both
        Start-Service GlideSecure
        Wait-Until { [IO.Directory]::GetFiles('\\.\pipe\') -contains $pipeC }
        $s = Start-Probe admin 'window', '20', $work
        Start-Sleep 2
        if ($comes) {
            Start-Service GlideSecureBroker
            Check 'the broker comes after the set-up window: that waits, and is open then' (Wait-For { (Peek-Probe $s) -match '^ready for' } 10) (Peek-Probe $s)
            $s.Process.Kill()
        } else { Check 'no broker comes: it says so' (Wait-For { (Peek-Probe $s) -match '^Closed\(NoBroker\)' } 10) (Peek-Probe $s) }
    }
    Start-Both
    Stop-Both
    $s = Start-Probe user 'serve', $pipeC, '200'
    Wait-Until { (Peek-Probe $s) -contains 'created' }
    Start-Both
    Check 'it stays taken: the log says so' (Wait-For { @((Get-Log) -match 'No computer can be allowed .*GlideSecureSetup: .*Another program has this name').Count -gt $said } 30) (Get-Log)
    $s.Process.Kill()
    # An instance of the service's own would keep the name.
    Check 'and the service has no part in it' (Wait-For { [IO.Directory]::GetFiles('\\.\pipe\') -notcontains $pipeC } 5)
    Stop-Both
    Start-Both
    Check 'the key is still the same' ((Get-FileHash "$data\broker.key").Hash -eq $key)

    # ---- signing out ----

    $v = Start-Probe there 'viewer', '2', '300'
    Wait-Until { (Peek-Probe $v) -match 'screen' }
    Check 'before signing out' ((Probe user 'places') -match 'allowed')
    logoff.exe (Get-UserSession)
    Check 'signing out shuts its pipe' (Wait-For { -not ((Probe user 'places') -match 'allowed') })
    Check 'and no other' ((Probe admin 'status')[0] -like 'list:*')
    Start-Session
    Check 'signing in again opens one' (Wait-For { (Probe there 'status')[0] -like 'list:*' })

    # ---- one account in two sessions ----

    # Each has a pipe of its own, and Windows lets the account open both. The broker ends the wrong ones. Without the role for
    # it, a server has two sessions at most. So it is the account at the screen that signs in once more, from away.
    $server = 'HKLM:\SYSTEM\CurrentControlSet\Control\Terminal Server'
    $here = (Get-Process -Id $PID).SessionId
    $places = Get-Places user
    logoff.exe (Get-UserSession)
    Wait-Until { -not (Get-UserSessions).Count }
    Set-ItemProperty $server fSingleSessionPerUser 0
    Set-LocalUser -Name $env:USERNAME -Password $password
    # With a computer that is allowed for it.
    Stop-Both
    $before = [IO.File]::ReadAllText("$data\viewers.json")
    $list = $before | ConvertFrom-Json
    $list.viewers = @($list.viewers) + @(& $line $one $admin 1)
    [IO.File]::WriteAllText("$data\viewers.json", ($list | ConvertTo-Json -Depth 4))
    Start-Both
    $its = (Probe admin 'status')[0]
    Start-Session $env:USERNAME
    $twice = Get-UserSessions $env:USERNAME
    $good = Wait-For { (Get-Places admin).Count -eq 2 }
    $places = $places + (Get-Places admin)
    Check 'signed in twice: two pipes' ($good -and $twice.Count -eq 2 -and $twice -contains $here) "sessions $twice", "places $(Get-Places admin)"
    foreach ($s in $twice) {
        $r = Probe-System "in $s status"
        Check "a program in session $s finds its own" ($its -like 'list: Mac 1*' -and $r[0] -eq $its) ($r + $its)
        $r = Probe-System "in $s viewer 1 2"
        Check 'and a viewer there too' ($r -match $(if ($s -eq $here) { 'screen Desktop' } else { 'screen OtherSession' })) $r
    }

    # ---- somebody else gets a place that is free again ----

    # The one before never stops trying, from the session at the screen: that is another one, so nobody ever answers it.
    $twice | Where-Object { $_ -ne $here } | ForEach-Object { logoff.exe $_ }
    Stop-Both
    [IO.File]::WriteAllText("$data\viewers.json", $before)
    Start-Both
    Check 'the second one signs out' (Wait-For { (Get-Places admin).Count -eq 1 -and (Get-UserSessions $env:USERNAME).Count -eq 1 })
    $again = Start-Probe user 'again', '45'
    Start-Session glideother
    $s = (Get-UserSessions glideother)[0]
    $good = Wait-For { (Probe-System "in $s status")[0] -like 'list:*' }
    $r = Probe-System "in $s status"
    Check 'somebody else signs in and sees an empty list' ($good -and "$($r[0])".Trim() -eq 'list:') $r
    $new = @((Probe-System "in $s places") | Where-Object { $_ -match 'allowed' } | ForEach-Object { [int]($_ -replace ':.*') })
    Check 'at a place that is free again' ($new.Count -eq 1 -and $places -contains $new[0]) "$new", "before: $places"
    Check "the one before doesn't get in there" (-not (Get-Places user).Count) (Probe user 'places')
    $r = Probe-System "in $s viewer 2 2"
    Check 'and its computer is not allowed there' ($r -match 'AuthResult\(1\)' -and -not ($r -match 'screen')) $r
    $r = Read-Probe $again 60
    $m = [regex]::Match("$r", 'asked (\d+), failed (\d+)')
    Check 'nor was it ever answered meanwhile' ($m.Success -and [int]$m.Groups[1].Value -gt 3 -and $m.Groups[1].Value -eq $m.Groups[2].Value) $r
    logoff.exe $s
    Wait-Until { -not (Get-UserSessions glideother).Count }
    Set-ItemProperty $server fSingleSessionPerUser 1
    Start-Session
    Check 'and the first one signs in again' (Wait-For { (Probe there 'status')[0] -like 'list:*' })

    # ---- the program that presses a key at the clock ----

    # These machines draw the clock on the sign-in screen, where nobody has to press anything. So the probe calls
    # what the service calls, as SYSTEM and from its folder, and is started in the place of that program.
    Copy-Item "$work\secure-probe.exe" $program
    # What the program for the key can do, in its place: $r is what its starter says, $k what it says itself. That one is ended
    # after a moment. On a slow machine it may not have said everything by then: so once more, up to a minute.
    function Press-Key {
        $t = [Diagnostics.Stopwatch]::StartNew()
        do { $r, $k, $left = Press-KeyOnce } until ($k -contains 'done' -or $left.Count -or $t.Elapsed.TotalSeconds -gt 60)
        $r, $k, $left
    }
    function Press-KeyOnce {
        Remove-Item "$work\key.txt" -ErrorAction SilentlyContinue
        $out = "$work\press.txt"
        $a = New-ScheduledTaskAction -Execute "$program\secure-probe.exe" -Argument "$out press $((Get-Process -Id $PID).SessionId)"
        Register-ScheduledTask glidepress -Action $a -Principal (New-ScheduledTaskPrincipal -UserId SYSTEM -LogonType ServiceAccount -RunLevel Highest) | Out-Null
        Start-ScheduledTask glidepress
        Wait-Until { (Test-Path $out) -and (Get-Content $out) -contains 'done' }
        # The probe itself is one of them, and ends a moment after its last line.
        $still = { @(Get-Process secure-probe -ErrorAction SilentlyContinue | Where-Object Path -like "$program\*") }
        Wait-Until { -not @(& $still).Count } 20
        $left = @(& $still)
        Unregister-ScheduledTask glidepress -Confirm:$false
        $r = @(Get-Content $out)
        $k = @(Get-Content "$work\key.txt" -ErrorAction SilentlyContinue)
        $r, $k, $left
    }
    $r, $k, $left = Press-Key
    Check 'the program for the key starts by its full path' ($r -contains 'press: allowed' -and $k -contains "path $program\secure-probe.exe") ($r + $k)
    Check 'as the user at the screen, without the rights of an administrator' ($k -contains "account $admin" -and $k -contains 'elevated 0, administrator 0, level 0x2000')
    Check "an administrator's ordinary programs can't begin a set-up" ($k -contains 'the set-up pipe: refused 0x80070005') $k
    Check 'it is handed no handles down' ($r -contains 'a handle to hand down: true' -and $k -contains 'handed down: false')
    Check 'it starts nothing itself' ($k -contains 'starts another program: false')
    $ms = [int][regex]::Match($r -join "`n", 'ms (\d+)').Groups[1].Value
    Check 'it is ended when it takes too long' ($ms -ge 1400 -and $ms -le 4000 -and -not $left.Count -and $k -notcontains 'still there') "$ms ms, left: $($left.Count)"
    Remove-Item "$program\secure-probe.exe"

    # ---- set-up: a viewer gets on the list ----

    Stop-Both
    Remove-Item "$data\viewers.json"
    Start-Both
    $six = (Probe admin 'public', '6')[0]
    function Get-Allowed { if (Test-Path "$data\viewers.json") { , @((Get-Content "$data\viewers.json" -Raw | ConvertFrom-Json).viewers) } else { , @() } }
    # A viewer that asks, and its code.
    function Start-Pairing {
        $p = Start-Probe admin 'pair', '6', '300', $answers
        Wait-Until { (Peek-Probe $p) -match '^code|AuthResult|^end' }
        $p
    }
    function Get-Code($P) { [int][regex]::Match((Peek-Probe $P) -join "`n", '(?m)^code (\d+)').Groups[1].Value }
    function Say-Code([int]$Code) { [IO.File]::WriteAllText("$answers\code", "$Code") }
    $p = Start-Pairing
    Check 'without the window at the PC nobody can ask' (-not ((Peek-Probe $p) -match '^code') -and (Peek-Probe $p) -match 'AuthResult') (Peek-Probe $p)
    if (-not $p.Process.HasExited) { $p.Process.Kill() }
    $o = Start-Probe admin 'offered', '300'
    Wait-Until { (Peek-Probe $o) -match 'window: false' }
    $w = Start-Probe admin 'window', '600', $answers
    Check 'the window opens set-up, for the account that Windows names' (Wait-For { (Peek-Probe $w) -contains "ready for $(whoami)" }) (Peek-Probe $w)
    Check 'the program of this account hears that' ((Probe admin 'status')[0] -eq 'list, set-up is open: ') (Probe admin 'status')
    Check "the other account's doesn't" ((Probe there 'status')[0] -eq 'list: ') (Probe there 'status')
    $null = Wait-For { (Peek-Probe $o) -match 'window: true' }
    # And nothing more.
    Start-Sleep 5
    $r = Peek-Probe $o
    $o.Process.Kill()
    Check 'a viewer hears of the broker, and when set-up opens' ($r.Count -eq 2 -and $r[0] -match 'Caps.*window: false' -and $r[1] -match 'Caps.*window: true') $r
    $r = Probe admin 'window', '3', $answers
    Check 'a second window gets nothing' ($r[0] -like 'no set-up:*') $r

    # A wrong code.
    $p = Start-Pairing
    $code = Get-Code $p
    Check 'the window hears who asks' (Wait-For { (Peek-Probe $w) -contains '1 asks: Mac 6' }) (Peek-Probe $w)
    Say-Code (($code + 1) % 1000000)
    Check 'a wrong code ends the attempt' (Wait-For { (Peek-Probe $w) -match 'Failed.*n: 1.*WrongCode' }) (Peek-Probe $w)
    # The probe reads on after its person has answered.
    New-Item "$answers\no" | Out-Null
    Check 'and the viewer hears that' (Wait-For { (Peek-Probe $p) -match 'AuthResult\([1-9]' }) (Peek-Probe $p)
    if (-not $p.Process.HasExited) { $p.Process.Kill() }
    Check 'the window never hears the code' (-not (((Peek-Probe $w) -join ' ') -match "\b0*$code\b")) ''

    # What `$Picture` gives, once the screen has come to rest: when two pictures in a row are the same.
    function Get-Still([scriptblock]$Picture, [string]$File) {
        $seen = @{ Hash = ''; Says = @() }
        $null = Wait-For { $last = $seen.Hash; $seen.Says = & $Picture; $seen.Hash = (Get-FileHash $File).Hash; $seen.Hash -eq $last }
        , @($seen.Says)
    }

    # The right one, then the comparison on the Ctrl+Alt+Del screen.
    $look = { param($Name) Probe-System "look $((Get-Process -Id $PID).SessionId) $answers\$Name.bmp" }
    $p = Start-Pairing
    Wait-Until { (Peek-Probe $w) -contains '2 asks: Mac 6' }
    $r = & $look 'before'
    Check 'before the code was typed, Glide shows nothing on the protected desktop' ($r -contains "no window of Glide's") $r
    Say-Code (Get-Code $p)
    Check 'the right code' (Wait-For { (Peek-Probe $w) -match 'Compare.*n: 2' }) (Peek-Probe $w)
    Set-ItemProperty $uac SoftwareSASGeneration 1
    $null = Probe-System 'attention'
    $good = Wait-For { (& $look 'compare') -match "^Glide's window: \d{3}" }
    $r = Get-Still { & $look 'compare' } "$answers\compare.bmp"
    Check 'the Ctrl+Alt+Del screen shows a code' ($good -and $r -match "^Glide's window: \d{3}") ($r + (Peek-Probe $w))
    Check 'nobody is allowed yet' (-not (Get-Allowed).Count)
    # What any program can change for the whole session doesn't get to that screen.
    Check-Pointer 'nobody sees a pointer there' $r
    Type-AtThePc '~'
    Wait-Until { (& $look 'after') -contains "no window of Glide's" }
    $c = Start-Probe admin 'change', '700', $answers
    Check 'a program changes letters and pointer for everybody' ((Wait-For { (Peek-Probe $c) -contains 'changed' }) -and (Peek-Probe $c) -match 'fonts: [1-9]\d* gone, 1 new' -and (Peek-Probe $c) -contains 'pointer: true') (Peek-Probe $c)
    $null = Probe-System 'attention'
    Wait-Until { (& $look 'compare-changed') -match "^Glide's window: \d{3}" }
    $r = Get-Still { & $look 'compare-changed' } "$answers\compare-changed.bmp"
    Check-Pointer 'the pointer is still ours' $r
    Check 'and the picture is the same, dot for dot' ((Get-FileHash "$answers\compare.bmp").Hash -eq (Get-FileHash "$answers\compare-changed.bmp").Hash)
    [IO.File]::WriteAllText("$answers\end", '')
    $null = $c.Process.WaitForExit(60000)
    Type-AtThePc '~'
    $good = Wait-For { (& $look 'after') -contains "no window of Glide's" }
    Check 'after Esc it is gone' $good
    Check 'and set-up goes on' ((Probe admin 'status')[0] -eq 'list, set-up is open: ') (Peek-Probe $w)
    # The person says no on the viewer.
    New-Item "$answers\no" | Out-Null
    Check 'codes that differ: no' (Wait-For { (Peek-Probe $w) -match 'Failed.*n: 2.*NotConfirmed' }) (Peek-Probe $w)
    Check 'and nobody is on the list' (-not (Get-Allowed).Count -and (Probe admin 'status')[0] -eq 'list, set-up is open: ')
    if (-not $p.Process.HasExited) { $p.Process.Kill() }

    $p = Start-Pairing
    Wait-Until { (Peek-Probe $w) -contains '3 asks: Mac 6' }
    Say-Code (Get-Code $p)
    Wait-Until { (Peek-Probe $w) -match 'Compare.*n: 3' }
    New-Item "$answers\yes" | Out-Null
    Check 'codes that are the same: the viewer is allowed' (Wait-For { (Peek-Probe $w) -match 'Done.*n: 3' }) (Peek-Probe $w)
    Check 'and connected at once' (Wait-For { (Peek-Probe $p) -match 'screen Desktop Control None' }) (Peek-Probe $p)
    $r = Get-Allowed
    Check 'the file has it with its key and account, and only what the person chose' ($r.Count -eq 1 -and $r[0].key -eq $six -and $r[0].account -eq $admin -and $r[0].name -eq 'Mac 6' -and $r[0].lock -and -not $r[0].prompts) ($r | ConvertTo-Json -Compress)
    Check 'the file still belongs to SYSTEM' ((Get-Acl "$data\viewers.json").Owner -eq 'NT AUTHORITY\SYSTEM') (Get-Acl "$data\viewers.json").Owner
    Check 'then set-up is closed' ((Wait-For { $w.Process.HasExited }) -and (Probe admin 'status')[0] -eq "list: Mac 6 $six") (Probe admin 'status')
    Check 'the event log says who allowed it' ((Get-Log) -match 'Mac 6' -and (Get-Log) -match $admin) (Get-Log)
    if (-not $p.Process.HasExited) { $p.Process.Kill() }

    # The window goes while a viewer asks.
    $w = Start-Probe admin 'window', '600', $answers
    Wait-Until { (Peek-Probe $w) -match 'ready' }
    $p = Start-Pairing
    $w.Process.Kill()
    Check 'without its window set-up ends' (Wait-For { (Probe admin 'status')[0] -like 'list: *' }) (Probe admin 'status')
    if (-not $p.Process.HasExited) { $p.Process.Kill() }

    # ---- the set-up window itself, as the settings start it ----

    # What the installer leaves: both services off, and nobody on the list. The file has to stay SYSTEM's own.
    function Set-Off { Stop-Both; [IO.File]::WriteAllText("$data\viewers.json", '{"version":1,"viewers":[]}'); foreach ($s in 'GlideSecureBroker', 'GlideSecure') { sc.exe config $s start= disabled | Out-Null } }
    function Get-Services { (Get-Service GlideSecure, GlideSecureBroker | ForEach-Object { "$($_.Status) $($_.StartType)" }) -join ', ' }
    function Start-SetUp { Start-Process "$program\glide-secure.exe" '--setup' -PassThru }
    # What is in the window, once this is there and the window is on the screen, and a picture of it. Not `$What`: that is
    # Wait-For's own.
    function Wait-Page([string]$Text, [string]$Name) {
        $found = @{ Page = @() }
        $null = Wait-For { $found.Page = Probe admin 'set-up', "$answers\window-$Name.bmp"; $found.Page -match $Text -and $found.Page -contains 'on the screen: true' }
        , $found.Page
    }
    $noWindow = '^set-up windows: 0|^no window there'
    # Only when typed keys go to the window. Right after it has come, Space and Enter don't count.
    function Press([string]$Keys) {
        Wait-Until { $now = Probe admin 'set-up-ready'; ($now -contains 'on the screen: true' -and $now -contains 'in front: true') -or $now -match $noWindow }
        Start-Sleep -Milliseconds 1300
        $null = Probe admin 'set-up-keys', $Keys
    }
    # After something else was on the screen. On a PC that was just busy the window can notice late that it is back, and Enter
    # counts only a moment after that: then somebody has to press it once more, but not more often. Gives the number of times.
    function Close-Window($Of) {
        foreach ($n in 1, 2) {
            Press '$'
            # The window goes at once. The program that waits for it also waits for the services.
            if (Wait-For { $Of.HasExited -or (Probe admin 'set-up-ready') -match $noWindow } 10) { $null = $Of.WaitForExit(60000); return $n }
        }
        'it stays open'
    }
    function Get-Screen { (Probe admin 'on-screen')[0] }
    # A program with the user's ordinary rights shows a desktop of its own for less than a second. Then Windows goes back.
    # `-Busy all`: meanwhile it keeps every processor busy, with the highest priority that it may take. `-Busy pulse`: the same,
    # and it shows it only for a fraction of a second. `-Busy blink`: 25 ms, and the PC isn't busy.
    function Show-ShortCover([string]$Busy) {
        $out = "$work\short-cover.txt"
        if ($Busy) { [IO.File]::WriteAllText("$work\busy.txt", $Busy) }
        Remove-Item $out, "$work\cover.txt" -ErrorAction SilentlyContinue
        Copy-Item "$work\secure-probe.exe" $program
        $a = New-ScheduledTaskAction -Execute "$program\secure-probe.exe" -Argument "$work\cover.txt short-cover $((Get-Process -Id $PID).SessionId)"
        Register-ScheduledTask glidecover -Action $a -Principal (New-ScheduledTaskPrincipal -UserId SYSTEM -LogonType ServiceAccount -RunLevel Highest) | Out-Null
        Start-ScheduledTask glidecover
        $ended = { (Test-Path "$work\cover.txt") -and (Get-Content "$work\cover.txt") -match 'done|panicked' }
        if (-not (Wait-For $ended)) {
            Write-Host "     the short cover said: $(Get-Content $out, "$work\cover.txt" -ErrorAction SilentlyContinue)"
            Wait-Until $ended 1
        }
        Unregister-ScheduledTask glidecover -Confirm:$false
        Wait-Until { Remove-Item "$program\secure-probe.exe" -ErrorAction SilentlyContinue; -not (Test-Path "$program\secure-probe.exe") }
        Remove-Item "$work\busy.txt" -ErrorAction SilentlyContinue
        , @(Get-Content $out, "$work\cover.txt" -ErrorAction SilentlyContinue)
    }
    function Stop-Window { Get-CimInstance Win32_Process -Filter "Name='glide-secure.exe'" | Where-Object CommandLine -like '*--setup-window' | ForEach-Object { Stop-Process -Id $_.ProcessId -Force } }

    Set-Off
    Check 'the settings show that it is off, to a user too' ((Probe admin 'settings')[0] -eq 'Ok(Off)' -and (Probe user 'settings')[0] -eq 'Ok(Off)') ((Probe admin 'settings') + (Probe user 'settings'))
    $w = Start-SetUp
    $r = Wait-Page 'Waiting for the other computer' 'waiting'
    Check 'the set-up window is on a desktop of its own' ($r -contains 'on the screen: true' -and $r -match 'Allow another computer') $r
    Check 'and names the account' ($r -contains 'Static: Account on this PC:' -and $r -contains "Static: $(whoami)") $r
    Check 'it has started the services, but not for the next start of Windows' ((Get-Services) -eq 'Running Manual, Running Manual') (Get-Services)
    $r = (Get-Acl "$program\set-up.lock").Access.IdentityReference.Value
    Check 'nobody but administrators and SYSTEM can keep the next window away' (-not ($r | Where-Object { $_ -notin 'NT AUTHORITY\SYSTEM', 'BUILTIN\Administrators' }) -and $r) $r
    $r = Get-Still { Wait-Page 'Waiting' 'first' } "$answers\window-first.bmp"
    [IO.File]::WriteAllText("$work\desktop.txt", ($r -match '^desktop ' -replace '^desktop ')[0])
    Copy-Item "$work\secure-probe.exe" $program
    $null, $k, $null = Press-Key
    Remove-Item "$work\desktop.txt"
    # Windows can keep a program's file a little longer than its process.
    Check 'the test program is gone from the folder' (Wait-For { Remove-Item "$program\secure-probe.exe" -ErrorAction SilentlyContinue; -not (Test-Path "$program\secure-probe.exe") })
    Check 'the settings show that it is open' ((Probe admin 'settings') -contains 'on, set-up open: true') (Probe admin 'settings')
    Check "an administrator's ordinary programs can't open that desktop" ($k -contains "the set-up window's desktop: refused 0x80070005") $k
    $second = Start-SetUp
    Check 'a second window ends at once' ($second.WaitForExit(60000) -and $second.ExitCode -eq 6) $second.ExitCode
    Check 'and leaves the first one alone' ((Wait-Page 'Waiting' 'waiting') -contains 'on the screen: true' -and (Get-Services) -eq 'Running Manual, Running Manual') (Get-Services)

    $p = Start-Pairing
    $code = Get-Code $p
    $r = Wait-Page 'What may this computer do' 'asks'
    Check 'it names the computer that asks, and nothing is chosen' ($r -contains 'Static: Mac 6' -and -not ($r -match 'ticked') -and $r -contains 'Button off: Continue') $r
    # Space on the first box, past the second one to the field, and Enter.
    Press "_||$(($code + 1) % 1000000 | ForEach-Object ToString '000000')"
    $r = Wait-Page '^Button: Continue' 'typed'
    Check 'with a box and a code it can go on' ($r -contains 'Button ticked: Use the lock screen' -and $r -contains 'Button: Answer administrator prompts' -and $r -contains 'Button: Continue') $r
    Press '$'
    $r = Wait-Page "wasn't the right code" 'wrong'
    Check 'a wrong code' ($r -match "wasn't the right code" -and $r -match 'Waiting') $r
    New-Item "$answers\no" | Out-Null
    Wait-Until { (Peek-Probe $p) -match 'AuthResult\([1-9]' }
    if (-not $p.Process.HasExited) { $p.Process.Kill() }
    Remove-Item "$answers\no" -ErrorAction SilentlyContinue

    # The field for the code has the keys, and somebody asks for its menu. While that was open, the window saw nothing.
    $p = Start-Pairing
    $null = Wait-Page 'What may this computer do' 'asks'
    Press '||^'
    $p.Process.Kill()
    $r = Wait-Page 'stopped asking' 'menu'
    Check 'the field has no menu that would stop the window' ($r -match 'stopped asking') $r

    $p = Start-Pairing
    $r = Wait-Page 'What may this computer do' 'asks'
    Check 'nothing is left of the last attempt' (-not ($r -match 'ticked') -and $r -contains 'Edit: ' -and $r -contains 'Button off: Continue') $r
    Press "_||$((Get-Code $p).ToString('000000'))`$"
    $r = Wait-Page 'Press Ctrl\+Alt\+Del' 'compare'
    Check 'the right one: now to the Ctrl+Alt+Del screen' ($r -match 'Press Ctrl\+Alt\+Del') $r
    $null = Probe-System 'attention'
    $good = Wait-For { (& $look 'compare-window') -match "^Glide's window: \d{3}" }
    # Longer than anything else may be on the screen.
    Start-Sleep 3
    $r = & $look 'compare-window'
    Check 'the code is there' ($good -and $r -match "^Glide's window: \d{3}") $r
    Type-AtThePc '~'
    $r = Wait-Page 'Press Ctrl\+Alt\+Del' 'compare'
    Check 'Esc leads back to the window' ((Wait-For { (Wait-Page 'Press Ctrl' 'compare') -contains 'on the screen: true' })) $r
    Press '~$_'
    Start-Sleep 1
    Check 'Esc, Enter and Space do nothing there' ((Wait-Page 'Press Ctrl' 'compare') -match 'Press Ctrl')
    # The person confirms at the viewer while the PC still shows the Ctrl+Alt+Del screen, and takes their time.
    $null = Probe-System 'attention'
    Wait-Until { (& $look 'compare-window') -match "^Glide's window: \d{3}" }
    New-Item "$answers\yes" | Out-Null
    Check 'confirmed while the code is on the screen' (Wait-For { (Get-Allowed).Count -eq 1 }) (Get-Allowed | ConvertTo-Json -Compress)
    Start-Sleep 5
    Type-AtThePc '~'
    $r = Wait-Page 'This computer is allowed' 'done'
    Check 'the window is still there to say so' ((Wait-For { (Wait-Page 'is allowed' 'done') -contains 'on the screen: true' })) $r
    Check 'it says who is allowed what' ($r -contains 'Static: Mac 6' -and $r -contains 'Static: It can use the lock screen of this PC.') $r
    Check 'and that is what the file says' ((Get-Allowed).Count -eq 1 -and (Get-Allowed)[0].lock -and -not (Get-Allowed)[0].prompts) (Get-Allowed | ConvertTo-Json -Compress)
    Press '$'
    Check 'then the window goes' ($w.WaitForExit(60000) -and $w.ExitCode -eq 0) $w.ExitCode
    Check "and the user's desktop is back" ((Get-Screen) -eq 'Default') (Get-Screen)
    Check 'nothing keeps the next window away' (-not (Test-Path "$program\set-up.lock"))
    Check 'the services stay on, also after a restart' ((Get-Services) -eq 'Running Automatic, Running Automatic') (Get-Services)
    if (-not $p.Process.HasExited) { $p.Process.Kill() }

    # Somebody is allowed, but the services have stopped.
    Stop-Both
    $w = Start-SetUp
    $r = Wait-Page 'Waiting' 'again'
    Check 'the next set-up starts them, and says who is allowed already' ($r -contains 'Static: Already allowed for this account:' -and $r -contains 'Static: Mac 6' -and (Get-Services) -eq 'Running Automatic, Running Automatic') ($r + (Get-Services))
    Press '|$'
    Check 'after Cancel all is as before' ($w.WaitForExit(60000) -and $w.ExitCode -eq 5 -and (Get-Services) -eq 'Running Automatic, Running Automatic' -and (Get-Allowed).Count -eq 1) "$($w.ExitCode) $(Get-Services) $((Get-Allowed).Count)"

    # Lost recovery settings on live services. Neither process starts again to repair them.
    foreach ($s in $pair) {
        sc.exe failureflag $s 0 | Out-Null
        sc.exe failure $s reset= 0 actions= '' | Out-Null
    }
    $lost = & $limits
    # The same when set-up ends by itself, and Windows doesn't say whether they are on.
    $w = Start-SetUp
    $null = Wait-Page 'Waiting' 'waiting'
    Check 'set-up restores crash recovery even when both services already run' ($lost -ne $want -and (& $limits) -eq $want) (& $limits)
    $rights = ((sc.exe sdshow GlideSecureBroker) -join '').Trim()
    sc.exe sdset GlideSecureBroker ($rights -replace '^D:', 'D:(D;;CC;;;BA)') | Out-Null
    $null = Show-ShortCover
    $r = Wait-Page 'Something else was on the screen' 'unsure'
    $good = Wait-For { (Get-Log) -match 'Set-up: GlideSecureBroker: ' }
    Start-Sleep 2
    sc.exe sdset GlideSecureBroker $rights | Out-Null
    Check 'who was allowed before keeps that, also when Windows gives no answer about the services' ($good -and $r -match 'Something else' -and (Get-Services) -eq 'Running Automatic, Running Automatic') ($r + (Get-Services) + ((Get-Log) -match 'Set-up'))
    Press '$'
    Check 'then it goes, and they still run' ($w.WaitForExit(60000) -and $w.ExitCode -eq 5 -and (Get-Services) -eq 'Running Automatic, Running Automatic') "$($w.ExitCode) $(Get-Services)"

    # The service hangs, so nobody can look what is on the screen.
    $h = Suspend-It (Get-ServicePid GlideSecure)
    $w = Start-SetUp
    $null = Wait-Page 'One moment' 'moment'
    $c = Show-ShortCover
    $r = Wait-Page 'Something else was on the screen' 'covered-early'
    Check 'another desktop ends set-up before the service answers, however short' ($r -match 'Something else was on the screen' -and $c -contains 'covered: true' -and $c -contains 'elevated 0, administrator 0, level 0x2000') ($r + $c)
    Resume-It $h
    Press '$'
    Check 'then the window goes' ($w.WaitForExit(60000) -and $w.ExitCode -eq 5) $w.ExitCode
    Check 'the services are up again' (Wait-For { Test-Up }) (Get-Services)

    # What the settings show then, and their *Remove*.
    $r = Probe admin 'settings'
    Check 'the settings show who is allowed what' ($r[0] -eq 'on, set-up open: false' -and $r[1] -match '^Mac 6: .*prompts: false, lock: true') $r
    $r = Probe there 'settings'
    Check 'and another account sees nothing of it' ($r.Count -eq 1 -and $r[0] -eq 'on, set-up open: false') $r
    # The broker starts again and can't read the list.
    $good = [IO.File]::ReadAllText("$data\viewers.json")
    [IO.File]::WriteAllText("$data\viewers.json", 'x')
    Stop-Process -Id (Get-ServicePid GlideSecureBroker) -Force
    Check 'a list that nobody can read is no empty one' (Wait-For { (Probe admin 'settings')[0] -match 'Err.*Refused' }) (Probe admin 'settings')
    [IO.File]::WriteAllText("$data\viewers.json", $good)
    Check 'and it is there again as soon as the broker can read it' (Wait-For { (Probe admin 'settings') -match '^Mac 6: ' }) (Probe admin 'settings')
    $r = Probe admin 'settings-remove', '6'
    Check 'they can take it back' ($r[0] -eq 'Ok(())' -and -not (Get-Allowed).Count -and (Probe admin 'settings').Count -eq 1) ($r + (Probe admin 'settings'))

    # Something else comes to the screen.
    foreach ($how in 'open', 'closed') {
        $w = Start-SetUp
        $null = Wait-Page 'Waiting' 'waiting'
        # Space is down since then, and Windows repeats it.
        $c = Start-Probe admin 'cover', $how, '120', 'held'
        $r = Wait-Page 'Something else was on the screen' "covered-$how"
        Check "another desktop on the screen ends set-up ($how to administrators)" ($r -match 'Something else was on the screen' -and (Peek-Probe $c) -contains 'covered: true') ($r + (Peek-Probe $c))
        Check 'and the window is back on the screen to say so' ($r -contains 'on the screen: true') $r
        Wait-Until { (Peek-Probe $c) -match '^after that' }
        Check 'a key that was held when it came back does nothing' ((Peek-Probe $c) -contains 'repeated: 20, still there: true' -and (Peek-Probe $c) -contains 'after that still there: true') (Peek-Probe $c)
        # Windows can give the keys to the window itself then.
        $r = Probe admin 'set-up-active'
        Check 'but the next one closes it, also when Windows has made it the active one again' ($r -contains 'the keys: Close') $r
        Press $(if ($how -eq 'open') { '_' } else { '$' })
        Check 'then it goes' ($w.WaitForExit(60000) -and $w.ExitCode -eq 5) $w.ExitCode
        if (-not $c.Process.HasExited) { $c.Process.Kill() }
        Check "the user's desktop is back" ((Get-Screen) -eq 'Default') (Get-Screen)
    }

    # The part with the window crashes.
    $w = Start-SetUp
    $null = Wait-Page 'Waiting' 'waiting'
    Stop-Window
    Check "without its window the user's desktop is back too" ($w.WaitForExit(60000) -and $w.ExitCode -eq 1 -and (Get-Screen) -eq 'Default') "$($w.ExitCode) $(Get-Screen)"
    Check 'and the event log says why' ((Get-Log) -match 'Set-up: the window ended with') ((Get-Log) -match 'Set-up')

    # The trick: a program with the user's ordinary rights asks, and for a moment shows a copy of the window with its own code.
    Set-Off
    $w = Start-SetUp
    $null = Wait-Page 'Waiting' 'waiting'
    $p = Start-Pairing
    $null = Wait-Page 'What may this computer do' 'asks'
    $c = Show-ShortCover
    $r = Wait-Page 'Something else was on the screen' 'covered-short'
    Check 'a program without rights that shows something for a moment ends set-up' ($r -match 'Something else was on the screen' -and $r -contains 'on the screen: true' -and $c -contains 'covered: true' -and $c -contains 'elevated 0, administrator 0, level 0x2000') ($r + $c)
    Check 'the field for the code is gone, and nobody is allowed' (-not ($r -match '^Edit') -and -not (Get-Allowed).Count) $r
    if (-not $p.Process.HasExited) { $p.Process.Kill() }
    # Then Windows sometimes leaves no window in front, and typed keys would go nowhere.
    $r = Probe admin 'set-up-behind'
    Check 'with no window in front, the window takes the front again' ($r -contains 'the keys: Close' -and $r -contains 'in front: true') $r
    # Otherwise it would look like somebody at the PC, and a viewer would wait for a minute.
    Check 'without any input, and it is where it was' ($r -contains 'input meanwhile: false, the same place: true') $r
    $n = Close-Window $w
    Check 'then it goes' ($n -is [int] -and $w.ExitCode -eq 5) "$($w.ExitCode), Enter pressed: $n"

    # The same, and it tries to keep the window from looking meanwhile. A PC that is only busy ends nothing.
    foreach ($how in 'all', 'pulse') {
        Set-Off
        $w = Start-SetUp
        $null = Wait-Page 'Waiting' 'waiting'
        $p = Start-Pairing
        $null = Wait-Page 'What may this computer do' 'asks'
        $c = Start-Probe admin 'busy', '5'
        $null = $c.Process.WaitForExit(60000)
        $r = Wait-Page 'What may this computer do' 'asks'
        Check 'a PC that is busy for a while ends no set-up' ($r -match 'What may this computer do' -and (Peek-Probe $c) -contains 'done') ($r + (Peek-Probe $c))
        $c = Show-ShortCover -Busy $how
        $r = Wait-Page 'Something else was on the screen' "covered-busy-$how"
        Check "nor can it hide behind a busy PC ($how)" ($r -match 'Something else was on the screen' -and $c -contains 'covered: true' -and $c -contains 'priority: true true' -and $c -match 'busy all the time: true' -and $c -contains 'elevated 0, administrator 0, level 0x2000') ($r + $c)
        Check 'nobody is allowed then' (-not ($r -match '^Edit') -and -not (Get-Allowed).Count) $r
        if (-not $p.Process.HasExited) { $p.Process.Kill() }
        $n = Close-Window $w
        Check 'then it goes' ($n -is [int] -and $w.ExitCode -eq 5) "$($w.ExitCode), Enter pressed: $n"
    }
    # The thread that looks every 10 ms sees something this short each time. The window itself, which asks every 100 ms, sees
    # it in about one of four tries: so a single one wouldn't show that the thread is there.
    foreach ($n in 1..4) {
        Set-Off
        $w = Start-SetUp
        $null = Wait-Page 'Waiting' 'waiting'
        $c = Show-ShortCover -Busy blink
        $r = Wait-Page 'Something else was on the screen' 'covered-blink'
        Check "not even 25 ms stay unseen ($n)" ($r -match 'Something else was on the screen' -and $c -contains 'covered: true' -and $c -contains 'elevated 0, administrator 0, level 0x2000') ($r + $c)
        # Or it is still open.
        $times = if ($r -match 'Something else was on the screen') { Close-Window $w } else { Press '~' }
        Check 'then it goes' ($w.WaitForExit(60000)) "Enter pressed: $times"
    }
    Check 'the window has the priority that no such program can take' (-not ((Get-Log) -match 'real-time priority'))

    # The window crashes while it says that the computer is allowed.
    Set-Off
    $w = Start-SetUp
    $null = Wait-Page 'Waiting' 'waiting'
    $p = Start-Pairing
    $null = Wait-Page 'What may this computer do' 'asks'
    Press "_||$((Get-Code $p).ToString('000000'))`$"
    $null = Wait-Page 'Press Ctrl\+Alt\+Del' 'compare'
    Remove-Item "$answers\yes" -ErrorAction SilentlyContinue
    New-Item "$answers\yes" | Out-Null
    $r = Wait-Page 'This computer is allowed' 'done-again'
    Wait-Until { (Get-Services) -eq 'Running Automatic, Running Automatic' }
    Stop-Window
    Check 'the services stay on for somebody who is allowed, also when the window crashes then' ($w.WaitForExit(60000) -and $w.ExitCode -eq 1 -and (Get-Allowed).Count -eq 1 -and (Get-Services) -eq 'Running Automatic, Running Automatic') "$($w.ExitCode) $((Get-Allowed).Count) $(Get-Services) $r"
    if (-not $p.Process.HasExited) { $p.Process.Kill() }

    # The window crashes, a program keeps the screen, and a service hangs.
    Set-Off
    $w = Start-SetUp
    $null = Wait-Page 'Waiting' 'waiting'
    $h = Suspend-It (Get-ServicePid GlideSecureBroker)
    $c = Start-Probe admin 'cover', 'keep', '150'
    Wait-Until { (Peek-Probe $c) -contains 'covered: true' }
    Stop-Window
    $good = Wait-For { -not (Test-Path "$program\set-up.lock") }
    Check 'the next set-up could begin while a program keeps the screen' ($good -and -not $c.Process.HasExited) (Get-Services)
    # The next one starts the service again as soon as that has stopped.
    sc.exe config GlideSecureBroker start= demand | Out-Null
    $next = Get-Service GlideSecureBroker
    Resume-It $h
    $good = $false
    $t = [Diagnostics.Stopwatch]::StartNew()
    while (-not $good -and $t.ElapsedMilliseconds -lt 60000) { try { $next.Start(); $good = $true } catch { } }
    Start-Sleep 2
    Check 'and the old one stops nothing any more' ($good -and (Get-Services) -eq 'Running Disabled, Running Manual') "started: $good, $(Get-Services)"
    if (-not $c.Process.HasExited) { $c.Process.Kill() }
    Check 'and names the service that hung, also after a crash' ($w.WaitForExit(60000) -and $w.ExitCode -eq 8 -and (Get-Screen) -eq 'Default') "$($w.ExitCode) $(Get-Screen)"

    # A program keeps its own desktop on the screen, for as long as it likes. Nothing of Glide waits for that.
    Set-Off
    $w = Start-SetUp
    $null = Wait-Page 'Waiting' 'waiting'
    $c = Start-Probe admin 'cover', 'keep', '150'
    $good = Wait-For { (Get-Services) -eq 'Stopped Disabled, Stopped Disabled' }
    Check 'the services are off while a program keeps the screen' ($good -and (Get-Screen) -like 'closed*' -and -not $c.Process.HasExited) "$(Get-Services), $(Get-Screen)"
    if (-not $c.Process.HasExited) { $c.Process.Kill() }
    # Windows chooses what comes then: the window, or the user's desktop, and then the window goes by itself.
    if (-not $w.WaitForExit(6000)) { $null = Close-Window $w }
    Check "after that the user's desktop is back" ($w.WaitForExit(60000) -and $w.ExitCode -eq 5 -and (Wait-For { (Get-Screen) -eq 'Default' })) "$($w.ExitCode) $(Get-Screen)"

    # Nobody was allowed: the services go off again, also if a set-up before was interrupted. Meanwhile a program has changed letters and pointer for everybody.
    Set-Off
    Remove-Item "$answers\end"
    foreach ($s in 'GlideSecure', 'GlideSecureBroker') { sc.exe config $s start= demand | Out-Null }
    Start-Both
    $c = Start-Probe admin 'change', '700', $answers
    Wait-Until { (Peek-Probe $c) -contains 'changed' }
    $w = Start-SetUp
    $r = Get-Still { Wait-Page 'Waiting' 'changed' } "$answers\window-changed.bmp"
    Check 'the window has its own letters all the same' ((Get-FileHash "$answers\window-first.bmp").Hash -eq (Get-FileHash "$answers\window-changed.bmp").Hash)
    Check-Pointer 'and its own pointer' $r
    [IO.File]::WriteAllText("$answers\end", '')
    $null = $c.Process.WaitForExit(60000)
    # Enter does nothing until *Cancel* has the keys.
    Press '$'
    Start-Sleep 1
    Check 'Enter alone ends nothing' ((Wait-Page 'Waiting' 'waiting') -contains 'on the screen: true')
    Press '|$'
    Check 'Cancel ends it' ($w.WaitForExit(60000) -and $w.ExitCode -eq 5 -and (Get-Screen) -eq 'Default') "$($w.ExitCode) $(Get-Screen)"
    Check 'and the services are off again' (Wait-For { (Get-Services) -eq 'Stopped Disabled, Stopped Disabled' }) (Get-Services)
    # A service that hangs keeps nobody waiting: set-up says which one it is.
    foreach ($hangs in @(@('GlideSecureBroker', 8), @('GlideSecure', 7))) {
        Set-Off
        $w = Start-SetUp
        $null = Wait-Page 'Waiting' 'waiting'
        $h = Suspend-It (Get-ServicePid $hangs[0])
        Press '|$'
        $t = [Diagnostics.Stopwatch]::StartNew()
        $gone = $w.WaitForExit(25000)
        Check "set-up gives up when $($hangs[0]) hangs, and says so" ($gone -and $w.ExitCode -eq $hangs[1] -and (Get-Screen) -eq 'Default') "$($w.ExitCode) after $($t.ElapsedMilliseconds) ms, $(Get-Screen)"
        $off = @('GlideSecure', 'GlideSecureBroker' | Where-Object { (Get-ItemPropertyValue "HKLM:\SYSTEM\CurrentControlSet\Services\$_" Start) -eq 4 })
        Check 'and neither of them starts with Windows' ($off.Count -eq 2) $off
        Resume-It $h
        # It gets the request to stop only now. Until it has, Windows refuses another one.
        Check 'once it goes on, it stops by itself' (Wait-For { (Get-Service $hangs[0]).Status -eq 'Stopped' }) (Get-Services)
    }
    Set-Off
    # One of them can't be changed: the other one goes off all the same.
    $w = Start-SetUp
    $null = Wait-Page 'Waiting' 'waiting'
    $rights = ((sc.exe sdshow GlideSecure) -join '').Trim()
    sc.exe sdset GlideSecure ($rights -replace '^D:', 'D:(D;;DC;;;BA)') | Out-Null
    Press '|$'
    Check 'set-up turns off what it can, and names the other service' ($w.WaitForExit(60000) -and $w.ExitCode -eq 7 -and (Get-Services) -eq 'Running Manual, Stopped Disabled') "$($w.ExitCode) $(Get-Services)"
    Check 'and the event log says why' ((Get-Log) -match 'Set-up: GlideSecure: ') ((Get-Log) -match 'Set-up')
    sc.exe sdset GlideSecure $rights | Out-Null
    Set-Off
    $policy = 'HKLM:\SOFTWARE\Policies\Glide'
    New-Item $policy -Force | Out-Null
    Set-ItemProperty $policy SecureScreens 0
    $w = Start-SetUp
    $r = Wait-Page 'manages this PC' 'policy'
    Check 'a policy keeps them off' ($r -match "doesn't allow it" -and (Get-Services) -eq 'Stopped Disabled, Stopped Disabled') ($r + (Get-Services))
    Check 'and the settings say so' ((Probe admin 'settings')[0] -eq 'Ok(Policy)') (Probe admin 'settings')
    Remove-Item $policy
    Press '$'
    $null = $w.WaitForExit(60000)
    foreach ($s in 'GlideSecure', 'GlideSecureBroker') { sc.exe config $s start= demand | Out-Null }
    Start-Both
    Remove-ItemProperty $uac SoftwareSASGeneration

    } else {

    # ---- what the lock screen needs of all that ----

    # The services make their folder and the key. The first program as the test user takes long (17 s), and below a viewer
    # that runs for a minute waits for one. Then the test user signs in beside the screen.
    Start-Both
    $null = Probe user 'names'
    Start-Session
    Wait-Until { (Probe there 'status')[0] -like 'list:*' }
    # An empty list that the service has written itself: it refuses one that SYSTEM doesn't own, and it says who may read it.
    Stop-Both
    [IO.File]::WriteAllText("$data\viewers.json", (@{ version = 1; viewers = @(& $line $one $admin 1) } | ConvertTo-Json -Depth 4))
    icacls "$data\viewers.json" /setowner '*S-1-5-18' | Out-Null
    Start-Both
    Wait-Until { (Probe admin 'remove-all')[0] -eq 'Removed(true)' }
    $access = { param($File) (Get-Acl "$data\$File").Sddl.Replace('D:PAI', 'D:P') }
    Wait-Until { (& $access viewers.json) -eq (& $access broker.key) }
    # The first part leaves Windows like this.
    Set-ItemProperty $uac PromptOnSecureDesktop 0
    Remove-ItemProperty $uac SoftwareSASGeneration -ErrorAction SilentlyContinue

    }
    if ($Part -ne 1) { # up to the end, not indented

    # ---- the lock screen, last: the tests before it need the desktop ----

    Stop-Both
    $no = & $line $two $admin 2
    $no.lock = $false
    $list = @{ version = 1; viewers = @((& $line $one $admin 1), $no) } | ConvertTo-Json -Depth 4
    [IO.File]::WriteAllText("$data\viewers.json", $list)
    Start-Both
    $v = Start-Probe admin 'viewer', '1', '300', "$work\pics"
    Wait-Until { (Peek-Probe $v) -match 'Desktop' }
    Check 'the helper confirmed the desktop, and is gone' (Wait-For { -not (Get-Helper).Count } 3)
    $shown = { param($Viewer = $v) ((Peek-Probe $Viewer) -match ' screen ' | Select-Object -Last 1) -match 'screen Lock Control None' }
    # GitHub's machines sign in by themselves with a password from their image, which is changed below. On Server 2022
    # Windows does that at the lock screen too, right after Ctrl+Alt+Del, and never shows the password field then.
    Set-ItemProperty 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Winlogon' AutoAdminLogon '0'
    # For the end: a password that the test knows, and Caps Lock on.
    Set-LocalUser -Name $env:USERNAME -Password $password
    if (-not [Win.Nt]::CapsLock()) { [Win.Nt]::PressCapsLock() }
    Check 'Caps Lock is on' (Wait-For { [Win.Nt]::CapsLock() })
    $w = Start-Probe admin 'window', '300', $answers
    Wait-Until { (Peek-Probe $w) -match 'ready' }
    rundll32.exe user32.dll,LockWorkStation
    $good = Wait-For { (& $shown) -and (Peek-Probe $v) -match 'frame' }
    Check 'locking ends a set-up' (Wait-For { (Peek-Probe $w) -match 'Closed\(NotAtThePc\)' }) (Peek-Probe $w)
    $r = Peek-Probe $v
    $screens = @($r -match ' screen ' -replace '^\d+ ')
    # Server has its clock on the sign-in screen itself, so there is a picture of it at once.
    Check 'locking is noticed at once, and then the lock screen is shown' ($good -and ($screens -join ', ') -match 'screen Desktop Control None, screen Lock None None, screen Lock Control None$') $r
    $first = [IO.File]::Open("$work\pics\1.h264", 'Open', 'Read', 'ReadWrite'); $b = [byte[]]::new(64); $null = $first.Read($b, 0, 64); $first.Dispose()
    Check 'the first picture is a whole one, with everything a decoder needs' ("$b" -match '^0 0 0 1 (9 \d+ 0 0 0 1 )?(39|103) ' -and @($r -match 'frame')[0] -match 'frame 1 of .* whole$') "$b"
    $h = (Get-Helper)[0]
    $r = Probe admin 'token', $h.Id
    Check 'rights of the helper' ($r[0] -eq 'account S-1-5-18' -and $r[1] -eq 'privileges SeChangeNotifyPrivilege') $r
    $r = Probe user 'process', $h.Id
    Check 'a user and the process of the helper' ($r.Count -eq 6 -and -not ($r -match 'allowed')) $r
    $r = Probe admin 'memory', (Get-ServicePid GlideSecureBroker)
    Check 'the broker can read the pictures, and not write there' ($r.Count -eq 2 -and $r[0] -eq 'the memory: 0x2, made with 0x2' -and $r[1] -like 'write: refused*') $r
    # The service's own token opens the broker's process, and the one that it gives the helper doesn't.
    $out = "$work\as.txt"
    $a = New-ScheduledTaskAction -Execute "$work\secure-probe.exe" -Argument "$out as $(Get-ServicePid GlideSecureBroker) $(Get-ServicePid GlideSecure) $($h.Id)"
    Register-ScheduledTask glideas -Action $a -Principal (New-ScheduledTaskPrincipal -UserId SYSTEM -LogonType ServiceAccount -RunLevel Highest) | Out-Null
    Start-ScheduledTask glideas
    Wait-Until { (Test-Path $out) -and (Get-Content $out) -contains 'done' }
    Unregister-ScheduledTask glideas -Confirm:$false
    $r = @(Get-Content $out)
    Check "copying handles from the broker: the service may, the helper mustn't" (($r -match '^copy handles').Count -eq 2 -and $r[0] -eq 'copy handles: allowed' -and $r[1] -like 'copy handles: refused*') $r
    $null = Suspend-It $h.Id
    Check 'a helper that hangs: what it saw soon counts no more' (Wait-For { ((Peek-Probe $v) -match ' screen ' | Select-Object -Last 1) -match 'screen Lock None None' } 4) (Peek-Probe $v)
    Check 'and another one takes its place' (Wait-For { (& $shown) -and (Get-Helper).Count -eq 1 -and (Get-Helper)[0].Id -ne $h.Id }) (Peek-Probe $v)
    $h = (Get-Helper)[0]
    taskkill.exe /f /pid $h.Id | Out-Null
    Check 'the same when it was killed' ((Wait-For { (Get-Helper).Count -eq 1 -and (Get-Helper)[0].Id -ne $h.Id }) -and (Wait-For $shown)) (Peek-Probe $v)
    Check 'and the viewer heard both times that what it typed may be lost' (@((Peek-Probe $v) -match 'dropped OtherPrompt').Count -eq 2) (Peek-Probe $v)
    # The sign-in screen covers everything, but a second viewer without permission must not get it.
    $v2 = Start-Probe admin 'viewer', '2', '6', "$work\pics"
    $r = Read-Probe $v2
    Check 'a viewer that is not allowed to see the lock screen' (($r -match 'screen Lock None NotAllowed') -and -not ($r -match 'Lock Control|frame')) $r
    $null = $v.Process.WaitForExit(5000)
    $r = Peek-Probe $v
    $locked = ($r | Select-String 'screen Lock' | Select-Object -First 1)
    Check 'the desktop never came back' ($locked -and -not (@($r | Select-Object -Skip $locked.LineNumber) -match 'Desktop')) $r
    if (-not $v.Process.HasExited) { $v.Process.Kill() }
    Check 'without a viewer there is no helper' (Wait-For { -not (Get-Helper).Count } 5)

    # ---- a viewer types the password, while Caps Lock is on here ----

    $v = Start-Probe admin 'viewer', '1', '300', "$work\pics"
    Check 'a new viewer gets the lock screen' (Wait-For { (& $shown) -and (Peek-Probe $v) -match 'frame' }) (Peek-Probe $v)
    # Meant for another window: nothing of it arrives, and what comes after the answer counts again.
    [IO.File]::WriteAllText("$work\pics\type-wrong", "abc`n")
    Check 'input for another window is dropped' (Wait-For { (Peek-Probe $v) -match 'dropped OtherPrompt' }) (Peek-Probe $v)
    Wait-Until { (Peek-Probe $v) -match 'typed 4 keys' }
    # These machines want Ctrl+Alt+Del before the password field.
    [IO.File]::WriteAllText("$work\pics\type", '^')
    Check 'Ctrl+Alt+Del is dropped while Windows lets no service send it' (Wait-For { @((Peek-Probe $v) -match 'dropped OtherPrompt').Count -eq 2 }) (Peek-Probe $v)
    Set-ItemProperty $uac SoftwareSASGeneration 1
    $before = @((Peek-Probe $v) -match ' frame ').Count
    # And what is typed before the field is there is dropped as a whole: Enter behind half a password costs an attempt.
    [IO.File]::WriteAllText("$work\pics\type", "^ab`n")
    Check 'and brings up the password field when Windows does' (Wait-For { @((Peek-Probe $v) -match ' frame ').Count -gt $before }) (Peek-Probe $v)
    Check 'keys right behind it are dropped' (Wait-For { @((Peek-Probe $v) -match 'dropped OtherPrompt').Count -eq 3 }) (Peek-Probe $v)
    Start-Sleep 2
    Check 'the PC is still locked' (& $shown) (Peek-Probe $v)
    # Half a password stays for nobody: neither after the viewer has gone, nor for one that takes its place. If anything
    # were left, the password below would be wrong.
    [IO.File]::WriteAllText("$work\pics\type", 'abc')
    Wait-Until { (Peek-Probe $v) -match 'typed 3 keys' }
    Check 'Caps Lock is off while someone types from away' (Wait-For { -not [Win.Nt]::CapsLock() } 3)
    Start-Sleep 1
    $v.Process.Kill()
    Check 'the helper goes with the viewer' (Wait-For { -not (Get-Helper).Count } 5)
    Check 'and Caps Lock is back' ([Win.Nt]::CapsLock())
    $v = Start-Probe admin 'viewer', '1', '300', "$work\pics"
    Wait-Until { (& $shown) -and (Peek-Probe $v) -match 'frame' }
    # This one has also left the field, to the eye beside it.
    [IO.File]::WriteAllText("$work\pics\type", "def`t")
    Wait-Until { (Peek-Probe $v) -match 'typed 4 keys' }
    $h = (Get-Helper)[0].Id
    $before = $v
    $v = Start-Probe admin 'viewer', '1', '300', "$work\pics"
    Check 'another viewer takes over, with the same helper' ((Wait-For { (& $shown) -and (Peek-Probe $v) -match 'frame' }) -and (Get-Helper)[0].Id -eq $h) (Peek-Probe $v)
    if (-not $before.Process.HasExited) { $before.Process.Kill() }
    [IO.File]::WriteAllText("$work\pics\type", "$secret`n")
    $good = Wait-For { ((Peek-Probe $v) -match ' screen ' | Select-Object -Last 1) -match 'screen Desktop Control None' }
    Check 'the password unlocks the PC, with capital letters and digits' $good ((Peek-Probe $v) -notmatch ' frame ')
    Check 'then there is no helper any more' (Wait-For { -not (Get-Helper).Count } 5)
    Check 'and Caps Lock is on, as before' ([Win.Nt]::CapsLock())
    Check 'what was typed from away was cleared each time' (-not ((Get-Log) -match 'may still be in the field'))
    Start-Sleep 5
    Check 'the PC stays open while the viewer is there' (-not (Get-Process LogonUI -ErrorAction SilentlyContinue)) (Peek-Probe $v)

    # ---- locked again when the viewer has gone, also if the service was restarted meanwhile ----

    # `LogonUI` runs while a lock screen is there.
    $isLocked = { [bool](Get-Process LogonUI -ErrorAction SilentlyContinue | Where-Object SessionId -eq $console) }
    $console = (Get-Process -Id $PID).SessionId
    if (-not $v.Process.HasExited) { $v.Process.Kill() }
    $left = Get-Date
    Start-Sleep 3
    # As after a crash. One that is told to stop locks the PC at once, see below.
    $before = Get-ServicePid GlideSecure
    taskkill.exe /f /pid $before | Out-Null
    Wait-Until { (Get-ServicePid GlideSecure) -notin 0, $before -and (Test-Up) }
    $good = Wait-For $isLocked 45
    $after = ((Get-Date) - $left).TotalSeconds
    Check 'half a minute after the viewer went, the PC locks again' ($good -and $after -gt 25) "$([int]$after) s"
    # The service writes the line when it sees the lock screen itself, a moment later.
    Wait-Until { (Get-Log) -match 'is locked again' }
    $log = (Get-Log) -join ' | '
    Check 'the event log says who used the lock screen, how long, and that the PC was locked' ($log -match 'can use the lock screen now' -and $log -match 'used the lock screen for \d+ s and sent input' -and $log -match 'was unlocked after a computer' -and $log -match 'is locked again') $log
    Check 'and nothing that was typed' (-not $log.Contains($secret)) ''

    # ---- what the next viewer's first picture shows ----

    # Windows takes the keys that clear the field before it draws the empty field. The next viewer connects right after the
    # last key of the one before.
    function Open-Field([string]$Seconds) {
        # Viewers before this one count their pictures from 1 too.
        Remove-Item "$work\pics\*.h264" -Force -ErrorAction SilentlyContinue
        $p = Start-Probe admin 'viewer', '1', $Seconds, "$work\pics"
        Wait-Until { ((Peek-Probe $p) -match ' screen ' | Select-Object -Last 1) -match 'screen Lock Control None' -and (Peek-Probe $p) -match 'frame' }
        $n = @((Peek-Probe $p) -match ' frame ').Count
        [IO.File]::WriteAllText("$work\pics\type", '^')
        Wait-Until { @((Peek-Probe $p) -match ' frame ').Count -gt $n }
        Start-Sleep 2
        $p
    }
    function Get-LastPicture($P) { [int]([regex]::Matches(((Peek-Probe $P) -join "`n"), ' frame (\d+) of') | Select-Object -Last 1).Groups[1].Value }
    # The kept picture with this number, and another one: what the probe says, and the number of pixels in it.
    $kept = "$work\pics\kept"
    function Compare-Picture([string]$Number, [string]$Folder, [string]$Other) {
        $r = "$(Probe admin 'pictures', $kept, $Number, $Folder, $Other)"
        if ($r -notmatch '^(\d+) pixels differ') { throw "the pictures can't be compared: $r" }
        $r
        [int]$Matches[1]
    }
    # Gives the viewer that came.
    function Take-Over($From, [string]$Text) {
        Remove-Item "$work\pics\next" -Recurse -Force -ErrorAction SilentlyContinue
        New-Item -ItemType Directory "$work\pics\next" | Out-Null
        New-Item "$work\pics\next\wait" | Out-Null
        $p = Start-Probe admin 'viewer', '1', '300', "$work\pics\next"
        Start-Sleep 1
        # An empty file would be one that is still being written.
        [IO.File]::WriteAllText("$work\pics\type", $(if ($Text) { $Text } else { "`0" }))
        Wait-Until { (& $shown $p) -and (Peek-Probe $p) -match 'frame' }
        # Until the screen has come to rest, after a wrong password too.
        Start-Sleep 5
        if (-not $From.Process.HasExited) { $From.Process.Kill() }
        $p
    }
    $before = Open-Field 300
    $empty = Get-LastPicture $before
    [IO.File]::WriteAllText("$work\pics\type", 'wwwwwwwwwwww')
    Wait-Until { (Peek-Probe $before) -match 'typed 12 keys' }
    # Windows has taken the keys then, but draws the letters a moment later.
    New-Item -ItemType Directory $kept | Out-Null
    $last = @{}
    $good = Wait-For {
        Copy-Item "$work\pics\*.h264" $kept -Force
        # The last one may not be complete yet.
        try { $last.R = Compare-Picture $empty $kept 'last' } catch { $last.R = "$_", 0 }
        $last.R[1] -gt 200
    }
    Check 'letters in the field can be told from an empty one' $good $last.R[0]
    # Without another letter: this starts the other viewer.
    $v = Take-Over $before ''
    $r = Compare-Picture $empty "$work\pics\next" 1
    Check 'the first picture of the next viewer shows the empty field' ($r[1] -lt 200) $r[0]
    # And right after an Enter, which leaves nothing to clear. Windows draws the answer to it faster than the next viewer
    # can be there, so this holds without the wait too. That the wait comes then as well, only the tests without Windows
    # show.
    if (-not $v.Process.HasExited) { $v.Process.Kill() }
    $before = Start-Probe admin 'viewer', '1', '300', "$work\pics"
    Wait-Until { (& $shown $before) -and (Peek-Probe $before) -match 'frame' }
    $v = Take-Over $before "wwwwwwwwwwww`n"
    $r = Compare-Picture 'last' "$work\pics\next" 1
    Check "after an Enter it doesn't show the letters either (that says nothing about the wait)" ($r[1] -gt 200) $r[0]
    # Past the message about the wrong one.
    $n = @((Peek-Probe $v) -match ' frame ').Count
    [IO.File]::WriteAllText("$work\pics\next\type", "`n")
    Wait-Until { @((Peek-Probe $v) -match ' frame ').Count -gt $n }
    Start-Sleep 3
    [IO.File]::WriteAllText("$work\pics\next\type", "$secret`n")
    Check 'and then the right password unlocks the PC' (Wait-For { ((Peek-Probe $v) -match ' screen ' | Select-Object -Last 1) -match 'screen Desktop Control None' }) ((Peek-Probe $v) -notmatch ' frame ')

    # ---- a service that stops locks what a viewer has unlocked, also while that is still there ----

    Stop-Both
    Check 'a service that stops locks the PC at once' (Wait-For $isLocked 5)
    Check 'and the event log says that it did' ((Get-Log) -match 'was locked because this service is stopping') (Get-Log)
    Start-Both

    # ---- somebody at the PC types their own password when the viewer's connection ends ----

    # The next viewer could look at them with the eye beside the field. So it gets nothing until nobody has pressed a key
    # at the PC for a minute, and then the field is empty: otherwise its password would be wrong.
    rundll32.exe user32.dll,LockWorkStation
    if (-not $v.Process.HasExited) { $v.Process.Kill() }
    $before = Open-Field 300
    [IO.File]::WriteAllText("$work\pics\type", 'abc')
    Wait-Until { (Peek-Probe $before) -match 'typed 3 keys' }
    Start-Sleep -Milliseconds 300
    # One key is enough, also soon after the viewer's Ctrl+Alt+Del.
    Type-AtThePc 'x'
    $quiet = [Diagnostics.Stopwatch]::StartNew()
    $v = Start-Probe admin 'viewer', '1', '300', "$work\pics"
    Wait-Until $shown
    Start-Sleep 2
    Check 'the next viewer sees nothing while somebody may be typing at the PC' ((& $shown) -and -not ((Peek-Probe $v) -match 'frame')) (@(Peek-Probe $v) + 'the one before:' + (Peek-Probe $before))
    # It goes, and the helper with it. The next helper hasn't typed anything itself and has never seen anybody at the PC.
    if (-not $before.Process.HasExited) { $before.Process.Kill() }
    $h = (Get-Helper)[0].Id
    $v.Process.Kill()
    $v = Start-Probe admin 'viewer', '1', '300', "$work\pics"
    $good = Wait-For { (Peek-Probe $v) -match 'frame' } 100
    $s = $quiet.Elapsed.TotalSeconds
    Check 'nor does one that connects again, with another helper, until a minute later' ($good -and $s -gt 50 -and (Get-Helper)[0].Id -ne $h) "$([int]$s) s"
    [IO.File]::WriteAllText("$work\pics\type", "$secret`n")
    Check 'and the field is empty then' (Wait-For { ((Peek-Probe $v) -match ' screen ' | Select-Object -Last 1) -match 'screen Desktop Control None' }) ((Peek-Probe $v) -notmatch ' frame ')

    # When no other viewer comes, their letters stay, so that they can finish it. The viewer's first letter happens to be
    # the right one: if anything were missing or cleared, the PC would stay locked.
    rundll32.exe user32.dll,LockWorkStation
    if (-not $v.Process.HasExited) { $v.Process.Kill() }
    $v = Open-Field 300
    [IO.File]::WriteAllText("$work\pics\type", $secret.Substring(0, 1))
    Wait-Until { @((Peek-Probe $v) -match 'typed 1 keys').Count -eq 2 }
    Start-Sleep 1
    Type-AtThePc $secret.Substring(1, 4)
    $v.Process.Kill()
    Check 'the helper goes while somebody types at the PC' (Wait-For { -not (Get-Helper).Count } 5)
    Check 'it leaves the field alone, and the event log says so, as the time before' (Wait-For { @((Get-Log) -match 'may still be in the field: somebody').Count -eq 2 }) (Get-Log)
    Type-AtThePc "$($secret.Substring(5))`$"
    $v = Start-Probe admin 'viewer', '1', '300', "$work\pics"
    Check 'and they finish their password' (Wait-For { ((Peek-Probe $v) -match ' screen ' | Select-Object -Last 1) -match 'screen Desktop Control None' }) (Peek-Probe $v)
    if (-not $v.Process.HasExited) { $v.Process.Kill() }
    # Windows doesn't tell a service who typed the password, so this lock happens too, once.
    Check 'as the viewer had typed there too, the PC locks once more' (Wait-For $isLocked 45)

    # The same if no viewer has typed anything: one that only looked, and then none at all, so that no helper was there
    # when they began.
    foreach ($who in 'a viewer that only looked', 'nobody') {
        if ($who -eq 'nobody') {
            Start-Sleep 5
            rundll32.exe user32.dll,LockWorkStation
            Wait-Until $isLocked
            Start-Sleep 4
            $null = Probe-System 'attention'
            Start-Sleep 4
        } else {
            $v = Open-Field 300
        }
        Type-AtThePc $secret.Substring(0, 5)
        if (-not $v.Process.HasExited) { $v.Process.Kill() }
        Wait-Until { -not (Get-Helper).Count }
        $v = Start-Probe admin 'viewer', '1', '300', "$work\pics"
        Wait-Until $shown
        Start-Sleep 2
        Check "somebody types at the PC, and before that there was $who`: the next one sees nothing" ((& $shown) -and -not ((Peek-Probe $v) -match 'frame')) (Peek-Probe $v)
        Type-AtThePc "$($secret.Substring(5))`$"
        Check 'and they finish their password' (Wait-For { ((Peek-Probe $v) -match ' screen ' | Select-Object -Last 1) -match 'screen Desktop Control None' }) (Peek-Probe $v)
        if (-not $v.Process.HasExited) { $v.Process.Kill() }
    }
    # What they pressed in the first three seconds of the lock screen makes nobody wait: it can be Windows+L coming up. But
    # if it was letters, they go before the first picture. When the PC's clock is set back, the lock screen looks that new.
    Start-Sleep 5
    rundll32.exe user32.dll,LockWorkStation
    Wait-Until $isLocked
    Start-Sleep 4
    $null = Probe-System 'attention'
    Start-Sleep 4
    Type-AtThePc 'wwwwwwwwwwww'
    Remove-Item "$work\pics\*.h264" -Force -ErrorAction SilentlyContinue
    # Windows puts its clock right again within seconds, from the network or from the machine that it runs on. The helper
    # must have seen the wrong one, so not meanwhile.
    $right = @(Get-Service w32time, vmictimesync -ErrorAction SilentlyContinue | Where-Object Status -eq 'Running')
    $right | Stop-Service -Force -ErrorAction SilentlyContinue  # the check below says if that wasn't enough
    $since = [Diagnostics.Stopwatch]::StartNew()
    $real = Get-Date
    Set-Date $real.AddMinutes(-2) | Out-Null
    $v = Start-Probe admin 'viewer', '1', '300', "$work\pics"
    try {
        $good = Wait-For { (& $shown) -and (Peek-Probe $v) -match 'frame' } 30
        $off = ($real + $since.Elapsed - (Get-Date)).TotalSeconds
    } finally {
        Set-Date ($real + $since.Elapsed) | Out-Null
        $right | Start-Service
    }
    $by = Get-WinEvent -FilterHashtable @{ LogName = 'System'; ProviderName = 'Microsoft-Windows-Kernel-General'; Id = 1 } -MaxEvents 4 -ErrorAction SilentlyContinue | ForEach-Object Message
    Check 'nothing else set the clock meanwhile' ([Math]::Abs($off - 120) -lt 5) "it is $off s behind, not 120. $by"
    Check 'letters from the first moments of the lock screen make nobody wait' $good "$([int]$since.Elapsed.TotalSeconds) s: $(Peek-Probe $v)"
    Start-Sleep 2
    $r = Compare-Picture $empty "$work\pics" 1
    Check 'but the first picture shows an empty field' ($r[1] -lt 200) $r[0]
    Type-AtThePc "$secret`$"
    Check 'and the password typed after that unlocks the PC' (Wait-For { ((Peek-Probe $v) -match ' screen ' | Select-Object -Last 1) -match 'screen Desktop Control None' }) (Peek-Probe $v)
    if (-not $v.Process.HasExited) { $v.Process.Kill() }
    # No viewer has sent anything, so Glide doesn't lock it now.
    rundll32.exe user32.dll,LockWorkStation
    Wait-Until $isLocked

    # ---- a policy that turns off locking ----

    $policies = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Policies\System'
    New-Item $policies -Force | Out-Null
    Set-ItemProperty $policies DisableLockWorkstation 1
    $v = Start-Probe admin 'viewer', '1', '300', "$work\pics"
    Check 'where locking is turned off, the lock screen stays closed' (Wait-For { ((Peek-Probe $v) -match ' screen ' | Select-Object -Last 1) -match 'screen Lock None Policy' }) (Peek-Probe $v)
    Remove-ItemProperty $policies DisableLockWorkstation
    Check 'and without that policy it opens' (Wait-For $shown) (Peek-Probe $v)
    # The field is cleared before the first picture. Ended in the middle of that, the helper leaves its own keys behind as
    # the last input, and nobody knows whose they were: then the next viewer waits for a minute.
    Wait-Until { (Peek-Probe $v) -match 'frame' }

    # ---- unlocked at the PC, and locked again at once ----

    # Nobody types there now, so the next viewer doesn't wait a minute. The helper of the one before is just ending, and the
    # new lock screen may have no window yet. When that is depends on the PC: so with and without a pause.
    foreach ($pause in 0, 100, 0, 100) {
        $null = Probe-System 'attention'
        Start-Sleep 4
        $typed = [Diagnostics.Stopwatch]::StartNew()
        Type-AtThePc "$secret`$"
        Wait-Until { ((Peek-Probe $v) -match ' screen ' | Select-Object -Last 1) -match 'screen Desktop Control None' }
        $v.Process.Kill()
        Start-Sleep -Milliseconds $pause
        rundll32.exe user32.dll,LockWorkStation
        Wait-Until $isLocked
        $v = Start-Probe admin 'viewer', '1', '300', "$work\pics"
        Check "nobody waits for whoever unlocked the PC and locked it again ($pause ms)" (Wait-For { (Peek-Probe $v) -match 'frame' } (50 - $typed.Elapsed.TotalSeconds)) (Peek-Probe $v)
    }

    # ---- wrong passwords: the viewer has to wait, longer each time ----

    # The count starts anew with the service. All the passwords above were less than ten minutes apart.
    $v.Process.Kill()
    Stop-Both
    Start-Both
    $v = Start-Probe admin 'viewer', '1', '300', "$work\pics"
    Wait-Until { (& $shown) -and (Peek-Probe $v) -match 'frame' }

    $n = @((Peek-Probe $v) -match ' frame ').Count
    [IO.File]::WriteAllText("$work\pics\type", '^')
    Wait-Until { (Peek-Probe $v) -match 'typed 1 keys' -and @((Peek-Probe $v) -match ' frame ').Count -gt $n }
    Start-Sleep 3
    # The second Enter closes Windows' message about the first.
    foreach ($n in 1..3) {
        [IO.File]::WriteAllText("$work\pics\type", "wrong`n")
        Wait-Until { @((Peek-Probe $v) -match 'typed 6 keys').Count -eq $n }
        if ($n -lt 3) {
            Start-Sleep 3
            [IO.File]::WriteAllText("$work\pics\type", "`n")
            Wait-Until { @((Peek-Probe $v) -match 'typed 1 keys').Count -eq 1 + $n }
            Start-Sleep 1
        }
    }
    [IO.File]::WriteAllText("$work\pics\type", "`n")
    Check 'after three wrong passwords nothing more is taken for some seconds' (Wait-For { (Peek-Probe $v) -match 'dropped Wait\([1-5]\)' } 4) (Peek-Probe $v)
    Check 'the event log says so' (((Get-Log) -join ' ') -match 'has sent 3 passwords to session \d+ through Glide without unlocking it') (Get-Log)
    $waits = [Diagnostics.Stopwatch]::StartNew()
    # Another connection, another helper and another broker don't get around it: the next one is the fourth.
    $v.Process.Kill()
    Wait-Until { -not (Get-Helper).Count }
    $before = Get-ServicePid GlideSecureBroker
    taskkill.exe /f /pid $before | Out-Null
    Wait-Until { (Get-ServicePid GlideSecureBroker) -notin 0, $before -and (Test-Up) }
    $v = Start-Probe admin 'viewer', '1', '300', "$work\pics"
    Wait-Until { (& $shown) -and (Peek-Probe $v) -match 'frame' }
    # The new ones can be there before the five seconds are over, and until then nothing counts.
    while ($waits.Elapsed.TotalSeconds -lt 6) { Start-Sleep -Milliseconds 200 }
    # Windows' message about the third one can have gone when another viewer comes. So this Enter counts as a try.
    [IO.File]::WriteAllText("$work\pics\type", "`n")
    Wait-Until { (Peek-Probe $v) -match 'typed 1 keys' }
    Start-Sleep 3
    [IO.File]::WriteAllText("$work\pics\type", "`n")
    Check 'connecting again to a new broker and a new helper: the count goes on' (Wait-For { ((Get-Log) -join ' ') -match 'has sent 4 passwords to session \d+ through Glide without unlocking it. It has to wait for 10 seconds' }) (Get-Log)
    Start-Sleep 11

    # ---- locking fails: the session is disconnected ----

    [IO.File]::WriteAllText("$work\pics\type", "$secret`n")
    Check 'unlocked once more' (Wait-For { ((Peek-Probe $v) -match ' screen ' | Select-Object -Last 1) -match 'screen Desktop Control None' }) ((Peek-Probe $v) -notmatch ' frame ')
    Start-Sleep 1
    Check "the right one isn't reported as a wrong one" (-not (((Get-Log) -join ' ') -match 'has sent 5 passwords')) (Get-Log)
    Set-ItemProperty $policies DisableLockWorkstation 1
    # So that Windows doesn't sign in again by itself.
    Set-ItemProperty 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Winlogon' AutoAdminLogon '0'
    Set-ItemProperty 'HKLM:\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Winlogon' ForceAutoLogon '0'
    if (-not $v.Process.HasExited) { $v.Process.Kill() }
    $state = { (query.exe session $console 2>&1) -join ' | ' }
    $good = Wait-For { (& $state) -match "\s$console\s+Disc" } 50
    Check 'where locking fails, the session is disconnected' $good (& $state)
    Check 'and the event log says so' (((Get-Log) -join ' ') -match "couldn't be locked. Glide keeps trying") (Get-Log)

    }
}
catch { $problems.Add("$_"); "$_"; $_.ScriptStackTrace }
Show-Log
"$($checks.Count) checks, at least $least expected"
if ($checks.Count -lt $least) { $problems.Add("only $($checks.Count) checks ran, not $least") }
if ($problems) { throw "$($problems.Count) problems: $($problems -join '; ')" }
"everything held$(if ($skipped) { ", not checked: $($skipped -join '; ')" })"
