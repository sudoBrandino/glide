<#
Glide viewer installer and setup assistant for Windows 10/11 (x64).

  irm https://raw.githubusercontent.com/sudoBrandino/glide/main/install.ps1 | iex

It downloads the latest release, checks it against SHA256SUMS, installs glide-client.exe (in
the folder an existing viewer already uses, so firewall rules keep applying), asks for the Mac's
address and whether the Mac may connect to this PC, saves both in the viewer's settings
(%APPDATA%\Glide\config.json, like the viewer's own setup window), offers Windows Firewall rules
for the viewer and for glide-host.exe (the Windows host, in the same zip), adds a Start menu
shortcut, optionally starts the viewer at sign-in, and starts it for pairing. Run it again to
update. No administrator rights are needed except for the optional firewall rules, which ask for
them separately.

If Glide was installed for all users with the MSI (Glide-<version>-windows-x64.msi, usually by an
organization: docs/DEPLOYMENT.md), this script steps aside: it neither installs a second copy nor
removes that one. Update or remove it with the MSI (Settings -> Apps, or msiexec).

The viewer dials the Mac when it knows the Mac's address, and also listens on TCP port 7420 so
the Mac can connect to it (unless that is turned off). Whichever direction the network allows
connects. glide-host.exe (a Mac controls this PC) listens on TCP port 7421 ("port" in
%APPDATA%\Glide\host.json). With the DisableLANMode policy (HKLM or HKCU
SOFTWARE\Policies\Glide) the viewer doesn't listen and no firewall rules are offered.

Options, with the script saved to a file (.\install.ps1 -Mac 192.168.1.50) or in one line:
  & ([scriptblock]::Create((irm https://raw.githubusercontent.com/sudoBrandino/glide/main/install.ps1))) -Mac 192.168.1.50
  -Version X.Y.Z   install that release instead of the latest one
  -Zip PATH        install from a downloaded Glide-Viewer zip instead of downloading
  -Dir PATH        install folder (default: the current viewer's folder, else %LOCALAPPDATA%\Glide)
  -Mac ADDRESS     the Mac's address: the viewer dials it, and also lets the Mac connect
  -NoListen        with -Mac: dial only, the viewer doesn't listen (config "accept_incoming": false)
  -Listen          forget the Mac's address: the viewer only waits for the Mac to connect
  -Yes             unattended: no questions, keep the connection settings unless -Mac or -Listen
                   says otherwise, no firewall rules, keep the sign-in entry as it is (a new
                   install gets none), don't start the viewer
  -NoLaunch        don't start the viewer at the end
  -Uninstall       remove the viewer, its shortcut and its sign-in entry (-Purge also removes the
                   settings, this PC's key and the pairing in %APPDATA%\Glide)
#>

# Everything runs in a child scope, parameters included: with `irm | iex` this script runs inside
# the caller's session, so it must not change their variables or preferences or leave functions
# behind, and must never call `exit` (that would close their PowerShell window). The options
# reach the block through @args, both when the script runs as a file and as a scriptblock.
& {
    param(
        [string]$Version,
        [string]$Zip,
        [string]$Dir,
        [string]$Mac,
        [switch]$NoListen,
        [switch]$Listen,
        [switch]$Yes,
        [switch]$NoLaunch,
        [switch]$Uninstall,
        [switch]$Purge
    )
    $ErrorActionPreference = 'Stop'
    $ProgressPreference = 'SilentlyContinue'   # Invoke-WebRequest is very slow with the progress bar
    if ([Environment]::OSVersion.Platform -ne 'Win32NT') {
        Write-Host 'error: the Glide viewer runs on Windows. On the Mac, use install.sh (see docs/INSTALL.md).' -ForegroundColor Red
        return
    }
    $Repo = if ($env:GLIDE_REPO) { $env:GLIDE_REPO } else { 'sudoBrandino/glide' }
    $Port = 7420
    $HostPort = 7421
    $ExeName = 'glide-client.exe'
    $HostExeName = 'glide-host.exe'
    $ShortcutName = 'Glide Viewer.lnk'
    $FirewallRule = 'Glide Viewer'          # the same name the viewer's setup window uses
    $HostFirewallRule = 'Glide Host'        # the same names the MSI uses
    $StartMenu = Join-Path ([Environment]::GetFolderPath('Programs')) $ShortcutName
    # Older versions of this script started the viewer at sign-in with a Startup folder shortcut;
    # now it is the same HKCU Run value the viewer's setup window writes.
    $Startup = Join-Path ([Environment]::GetFolderPath('Startup')) $ShortcutName
    $RunKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
    $RunValue = 'Glide Viewer'
    $ConfigDir = Join-Path $env:APPDATA 'Glide'
    $ConfigFile = Join-Path $ConfigDir 'config.json'
    $HostConfigFile = Join-Path $ConfigDir 'host.json'
    $state = @{ Step = 0 }
    $Interactive = -not $Yes

    function Step([string]$Text) {
        $state.Step++
        Write-Host ''
        Write-Host ("[{0}] {1}" -f $state.Step, $Text) -ForegroundColor Cyan
    }
    function Info([string]$Text) { Write-Host "    $Text" }
    function Ok([string]$Text) { Write-Host '    ' -NoNewline; Write-Host 'OK' -ForegroundColor Green -NoNewline; Write-Host " $Text" }
    function Warn([string]$Text) { Write-Host '    ' -NoNewline; Write-Host '!' -ForegroundColor Yellow -NoNewline; Write-Host " $Text" }

    function Ask([string]$Question, [string]$Default = '') {
        if (-not $Interactive) { return $Default }
        $hint = if ($Default) { " [$Default]" } else { '' }
        $answer = Read-Host "    $Question$hint"
        if ([string]::IsNullOrWhiteSpace($answer)) { return $Default }
        return $answer.Trim()
    }

    function Confirm([string]$Question, [bool]$Default) {
        if (-not $Interactive) { return $Default }
        $hint = if ($Default) { '[Y/n]' } else { '[y/N]' }
        while ($true) {
            $answer = Read-Host "    $Question $hint"
            if ([string]::IsNullOrWhiteSpace($answer)) { return $Default }
            switch -Regex ($answer.Trim()) {
                '^(y|yes)$' { return $true }
                '^(n|no)$' { return $false }
            }
        }
    }

    function Get-Download([string]$Url, [string]$OutFile) {
        Invoke-WebRequest -Uri $Url -OutFile $OutFile -UseBasicParsing -UserAgent 'glide-installer'
    }

    function Test-Port([string]$HostName, [int]$PortNumber) {
        $client = New-Object Net.Sockets.TcpClient
        try {
            $async = $client.BeginConnect($HostName, $PortNumber, $null, $null)
            if (-not $async.AsyncWaitHandle.WaitOne(3000)) { return $false }
            $client.EndConnect($async)
            return $true
        } catch { return $false } finally { $client.Close() }
    }

    function Split-HostPort([string]$Address) {
        if ($Address -match '^(.+):(\d+)$') { return @($Matches[1], [int]$Matches[2]) }
        return @($Address, $Port)
    }

    # Single-quoted PowerShell literal. PowerShell also ends a literal at the typographic quotes
    # U+2018..U+201B, so those are doubled too (doubling keeps the character), like ps_quote in
    # windows/src/setup.rs: a folder such as C:\Users\O<U+2019>Brien stays data.
    function Quote([string]$Text) { "'" + ($Text -replace '([''\u2018-\u201B])', '$1$1') + "'" }

    # Paths are compared as text, case-insensitively, never as wildcard patterns (a folder name
    # may hold [ or ]), and a folder only contains what starts with it plus a separator
    # (Downloads does not contain DownloadsOld).
    function Test-SamePath([string]$A, [string]$B) {
        if (-not $A -or -not $B) { return $false }
        return [string]::Equals($A.TrimEnd('\'), $B.TrimEnd('\'), [StringComparison]::OrdinalIgnoreCase)
    }
    function Test-UnderFolder([string]$Path, [string]$Folder) {
        if (-not $Path -or -not $Folder) { return $false }
        return ($Path.TrimEnd('\') + '\').StartsWith($Folder.TrimEnd('\') + '\', [StringComparison]::OrdinalIgnoreCase)
    }

    # A folder typed by the user (-Dir, the folder prompt): environment variables expanded,
    # quotes dropped, relative to the current folder, normalized (no .., no trailing \).
    function Resolve-InstallPath([string]$Path) {
        $p = [Environment]::ExpandEnvironmentVariables($Path.Trim().Trim('"'))
        if (-not $p) { throw 'the install folder is empty' }
        if (-not [IO.Path]::IsPathRooted($p)) {
            $p = [IO.Path]::Combine((Get-Location -PSProvider FileSystem).ProviderPath, $p)
        }
        $full = [IO.Path]::GetFullPath($p)
        if ($full -ne [IO.Path]::GetPathRoot($full)) { $full = $full.TrimEnd('\', '/') }
        return $full
    }

    # First line of `exe --version`, or $null. Started directly rather than with & so a [ in the
    # folder name isn't taken for a wildcard.
    function Get-ExeVersion([string]$Exe) {
        if (-not (Test-Path -LiteralPath $Exe -PathType Leaf)) { return $null }
        try {
            $psi = New-Object Diagnostics.ProcessStartInfo
            $psi.FileName = $Exe
            $psi.Arguments = '--version'
            $psi.UseShellExecute = $false
            $psi.CreateNoWindow = $true
            $psi.RedirectStandardOutput = $true
            $p = [Diagnostics.Process]::Start($psi)
            $out = $p.StandardOutput.ReadToEnd()
            [void]$p.WaitForExit(10000)
            return ($out -split "`r?`n" | Where-Object { $_.Trim() } | Select-Object -First 1)
        } catch { return $null }
    }

    function Start-Exe([string]$Exe, [string]$Arguments = '', [switch]$Hidden) {
        $psi = New-Object Diagnostics.ProcessStartInfo
        $psi.FileName = $Exe
        $psi.Arguments = $Arguments
        $psi.WorkingDirectory = [IO.Path]::GetDirectoryName($Exe)
        $psi.UseShellExecute = $true
        if ($Hidden) { $psi.WindowStyle = [Diagnostics.ProcessWindowStyle]::Hidden }
        # Glide's exes attach to the console of the terminal that starts them (for CLI output).
        # Not to this installer's window: it closes when the installer ends. The variable is
        # inherited through ShellExecute (UseShellExecute can't take an environment of its own).
        $old = $env:GLIDE_NO_PARENT_CONSOLE
        $env:GLIDE_NO_PARENT_CONSOLE = '1'
        try { [void][Diagnostics.Process]::Start($psi) } finally { $env:GLIDE_NO_PARENT_CONSOLE = $old }
    }

    # DisableLANMode (REG_DWORD, non-zero = LAN connections off) in HKLM or HKCU
    # SOFTWARE\Policies\Glide; either scope turns it on, as in the viewer
    # (windows/src/cloud/managed.rs). HKLM is read from the 64-bit view.
    function Test-LanModeDisabled {
        foreach ($hive in @([Microsoft.Win32.RegistryHive]::LocalMachine, [Microsoft.Win32.RegistryHive]::CurrentUser)) {
            try {
                $base = [Microsoft.Win32.RegistryKey]::OpenBaseKey($hive, [Microsoft.Win32.RegistryView]::Registry64)
                $key = $base.OpenSubKey('SOFTWARE\Policies\Glide')
                if (-not $key) { continue }
                try {
                    $v = $key.GetValue('DisableLANMode')
                    if ($null -ne $v -and $key.GetValueKind('DisableLANMode') -eq [Microsoft.Win32.RegistryValueKind]::DWord -and [int]$v -ne 0) { return $true }
                } finally { $key.Close() }
            } catch { }
        }
        return $false
    }

    # Settings files are read with dates kept as text: PowerShell 7 otherwise turns RFC 3339
    # strings (pinned_hosts.*.paired) into DateTime and writes them back in another format.
    # -DateKind exists from PowerShell 7.5; earlier versions keep the old behaviour.
    function ConvertFrom-JsonText([string]$Text) {
        if ((Get-Command ConvertFrom-Json).Parameters.ContainsKey('DateKind')) {
            return ($Text | ConvertFrom-Json -DateKind String)
        }
        return ($Text | ConvertFrom-Json)
    }

    # The port glide-host.exe listens on: "port" in host.json, else 7421.
    function Get-HostPort {
        try {
            if (Test-Path -LiteralPath $HostConfigFile) {
                $obj = ConvertFrom-JsonText ([IO.File]::ReadAllText($HostConfigFile))
                if ($obj -is [Management.Automation.PSCustomObject] -and $obj.PSObject.Properties['port']) {
                    $p = $obj.port -as [int]
                    if ($p -gt 0 -and $p -le 65535) { return $p }
                }
            }
        } catch { }
        return $HostPort
    }

    # Run a script elevated (Windows asks for administrator rights). The full path, so no
    # powershell.exe from the current folder or PATH is picked up, and -EncodedCommand (base64 of
    # UTF-16LE), so nothing in the script is re-parsed or has its spaces collapsed on the way.
    # Returns the exit code; throws when the user declines.
    function Invoke-Elevated([string]$Script) {
        $powershell = Join-Path $env:SystemRoot 'System32\WindowsPowerShell\v1.0\powershell.exe'
        $encoded = [Convert]::ToBase64String([Text.Encoding]::Unicode.GetBytes("`$ErrorActionPreference = 'Stop'; $Script"))
        $p = Start-Process -FilePath $powershell -Verb RunAs -Wait -PassThru -WindowStyle Hidden `
            -ArgumentList @('-NoProfile', '-NonInteractive', '-EncodedCommand', $encoded)
        return $p.ExitCode
    }

    function Get-ShortcutInfo([string]$Path) {
        if (-not (Test-Path -LiteralPath $Path)) { return $null }
        $lnk = (New-Object -ComObject WScript.Shell).CreateShortcut($Path)
        return @{ Target = $lnk.TargetPath; Arguments = $lnk.Arguments }
    }

    # No arguments: the viewer's settings say where to connect.
    function Set-Shortcut([string]$Path, [string]$Target) {
        [void][IO.Directory]::CreateDirectory([IO.Path]::GetDirectoryName($Path))
        $lnk = (New-Object -ComObject WScript.Shell).CreateShortcut($Path)
        $lnk.TargetPath = $Target
        $lnk.Arguments = ''
        $lnk.WorkingDirectory = [IO.Path]::GetDirectoryName($Target)
        $lnk.Description = 'Glide viewer: control your Mac'
        $lnk.Save()
    }

    # The exe the sign-in entry starts (the Run value holds it in double quotes, then --startup), or $null.
    function Get-RunExe {
        try { $v = (Get-ItemProperty -Path $RunKey -Name $RunValue -ErrorAction Stop).$RunValue } catch { return $null }
        if ($v -match '^"([^"]+)"') { return $Matches[1] }
        return $v
    }

    function Get-Autostart { return [bool](Get-RunExe) -or (Test-Path -LiteralPath $Startup) }

    function Set-Autostart([bool]$On, [string]$Exe) {
        # An older Startup shortcut may carry old arguments, and two entries would start it twice.
        if (Test-Path -LiteralPath $Startup) { Remove-Item -LiteralPath $Startup -Force }
        if ($On) {
            # --startup: sign-in opens the viewer without connecting, until Connect (the viewer's
            # config "connect_at_signin": true connects right away instead).
            New-ItemProperty -Path $RunKey -Name $RunValue -Value ('"' + $Exe + '" --startup') -PropertyType String -Force | Out-Null
        } else {
            Remove-ItemProperty -Path $RunKey -Name $RunValue -ErrorAction SilentlyContinue
        }
    }

    # The viewer's settings. Unknown keys are kept as they are; a file that isn't a JSON object is
    # moved to config.json.bad, as the viewer itself does.
    function Read-ViewerConfig {
        if (-not (Test-Path -LiteralPath $ConfigFile)) { return [pscustomobject]@{ version = 1 } }
        $obj = $null
        try { $obj = ConvertFrom-JsonText ([IO.File]::ReadAllText($ConfigFile)) } catch { $obj = $null }
        if ($obj -is [Management.Automation.PSCustomObject]) { return $obj }
        Move-Item -LiteralPath $ConfigFile -Destination "$ConfigFile.bad" -Force
        Warn "$ConfigFile was not valid; moved it to config.json.bad"
        return [pscustomobject]@{ version = 1 }
    }

    function Get-ConfigValue($Config, [string]$Name) {
        if ($Config.PSObject.Properties[$Name]) { return $Config.$Name }
        return $null
    }

    # $null removes the key (the viewer then uses its default).
    function Set-ConfigValue($Config, [string]$Name, $Value) {
        if ($null -eq $Value) { $Config.PSObject.Properties.Remove($Name); return }
        if ($Config.PSObject.Properties[$Name]) { $Config.$Name = $Value }
        else { $Config | Add-Member -NotePropertyName $Name -NotePropertyValue $Value }
    }

    # The viewer's lock: config.lock next to config.json, locked (whole file, exclusive) while a
    # viewer reads or writes config.json (windows/src/config.rs, lock_config). Waits up to 10 s.
    function Lock-ViewerConfig {
        $path = Join-Path $ConfigDir 'config.lock'
        $deadline = (Get-Date).AddSeconds(10)
        while ($true) {
            $fs = $null
            try {
                $fs = [IO.File]::Open($path, [IO.FileMode]::OpenOrCreate, [IO.FileAccess]::ReadWrite, [IO.FileShare]::ReadWrite)
                $fs.Lock(0, [long]::MaxValue)
                return $fs
            } catch [IO.IOException] {
                if ($fs) { $fs.Dispose() }
                if ((Get-Date) -gt $deadline) { throw }
                Start-Sleep -Milliseconds 100
            }
        }
    }

    # UTF-8 without a byte order mark (the viewer's JSON parser rejects one), written to a temp
    # file and renamed over the old one, holding the viewer's lock (a running viewer then never
    # reads a file mid-replace or renames its own save over this one at the same moment). The
    # lock is not held while the questions are asked, so the viewer stays usable meanwhile.
    function Save-ViewerConfig($Config) {
        [void][IO.Directory]::CreateDirectory($ConfigDir)
        $json = ConvertTo-Json -InputObject $Config -Depth 32
        $lock = $null
        try { $lock = Lock-ViewerConfig } catch { Warn "could not lock config.lock ($($_.Exception.Message)); saving config.json anyway" }
        try {
            $tmpFile = "$ConfigFile.tmp"
            [IO.File]::WriteAllText($tmpFile, $json + "`n", (New-Object Text.UTF8Encoding $false))
            Move-Item -LiteralPath $tmpFile -Destination $ConfigFile -Force
        } finally {
            if ($lock) {
                try { $lock.Unlock(0, [long]::MaxValue) } catch { }
                $lock.Dispose()
            }
        }
    }

    # Inbound firewall rules for glide-client.exe and glide-host.exe, at any path, from every
    # store (local and Group Policy). Reading them needs no elevation; it takes a few seconds, so
    # callers read them once.
    function Get-GlideRules {
        try {
            @(Get-NetFirewallApplicationFilter -ErrorAction Stop |
                Where-Object { $_.Program -like "*\$ExeName" -or $_.Program -like "*\$HostExeName" } |
                ForEach-Object {
                    $program = [Environment]::ExpandEnvironmentVariables($_.Program)
                    foreach ($r in @($_ | Get-NetFirewallRule -ErrorAction Stop)) {
                        if ("$($r.Direction)" -ne 'Inbound') { continue }
                        $pf = $r | Get-NetFirewallPortFilter -ErrorAction SilentlyContinue | Select-Object -First 1
                        [pscustomobject]@{
                            Program     = $program
                            DisplayName = $r.DisplayName
                            Action      = "$($r.Action)"
                            Enabled     = "$($r.Enabled)" -eq 'True'
                            Profile     = "$($r.Profile)"
                            Protocol    = $(if ($pf) { "$($pf.Protocol)" } else { 'Any' })
                            LocalPort   = $(if ($pf) { @($pf.LocalPort | ForEach-Object { "$_" }) } else { @('Any') })
                            Local       = "$($r.PolicyStoreSourceType)" -eq 'Local'
                        }
                    }
                })
        } catch { @() }
    }

    # Whether a rule's protocol and local ports take TCP connections on $PortNumber.
    function Test-RulePort($Rule, [int]$PortNumber) {
        if ($Rule.Protocol -notin @('Any', 'TCP', '6')) { return $false }
        foreach ($lp in $Rule.LocalPort) {
            if ($lp -eq 'Any') { return $true }
            if ($lp -match '^\d+$' -and [int]$lp -eq $PortNumber) { return $true }
            if ($lp -match '^(\d+)-(\d+)$' -and $PortNumber -ge [int]$Matches[1] -and $PortNumber -le [int]$Matches[2]) { return $true }
        }
        return $false
    }

    # The firewall profiles of the networks this PC is on (Private, Domain), not Public: rules
    # are only offered for those two. Private when it can't be told.
    function Get-NeededProfiles {
        $profiles = @()
        try {
            foreach ($c in @(Get-NetConnectionProfile -ErrorAction Stop)) {
                switch ("$($c.NetworkCategory)") {
                    'Private' { $profiles += 'Private' }
                    'DomainAuthenticated' { $profiles += 'Domain' }
                }
            }
        } catch { }
        $profiles = @($profiles | Select-Object -Unique)
        if ($profiles.Count -eq 0) { $profiles = @('Private') }
        return $profiles
    }

    # The Tailscale adapter's name when Windows put its network in the Public profile (it often
    # does: the tailnet is an "Unidentified network"); else $null. Rules for Private and Domain
    # networks don't apply there, so a Mac connecting over Tailscale would be refused.
    function Get-PublicTailscaleAlias {
        try {
            foreach ($a in @(Get-NetAdapter -ErrorAction Stop | Where-Object { $_.InterfaceDescription -like 'Tailscale*' })) {
                $p = Get-NetConnectionProfile -InterfaceIndex $a.ifIndex -ErrorAction SilentlyContinue | Select-Object -First 1
                if ($p -and "$($p.NetworkCategory)" -eq 'Public') { return $a.Name }
            }
        } catch { }
        return $null
    }

    # Tailscale's address ranges: 100.64.0.0/10 and fd7a:115c:a1e0::/48.
    $TailnetRanges = @('100.64.0.0/10', 'fd7a:115c:a1e0::/48')
    # One address (no CIDR, no range) in 100.64.0.0/10 or fd7a:115c:a1e0::/48.
    function Test-TailnetAddress([string]$Address) {
        $ip = $null
        if ($Address -match '^\d{1,3}(\.\d{1,3}){3}$') {
            if (-not [Net.IPAddress]::TryParse($Address, [ref]$ip)) { return $false }
            $b = $ip.GetAddressBytes()
            return $b[0] -eq 100 -and ($b[1] -band 0xC0) -eq 64
        }
        if ($Address -match '^[0-9A-Fa-f:]+$' -and $Address.Contains(':')) {
            if (-not [Net.IPAddress]::TryParse($Address, [ref]$ip)) { return $false }
            $b = $ip.GetAddressBytes()
            return $b.Length -eq 16 -and $b[0] -eq 0xfd -and $b[1] -eq 0x7a -and $b[2] -eq 0x11 -and $b[3] -eq 0x5c -and $b[4] -eq 0xa1 -and $b[5] -eq 0xe0
        }
        return $false
    }

    # Folder of a per-machine MSI install (packaging/windows/wix/Glide.wxs writes
    # HKLM\SOFTWARE\Glide\Installer InstallDir), if its viewer is there; else $null. Read from the
    # 64-bit registry view even in a 32-bit PowerShell.
    function Get-MsiInstallDir {
        try {
            $base = [Microsoft.Win32.RegistryKey]::OpenBaseKey([Microsoft.Win32.RegistryHive]::LocalMachine, [Microsoft.Win32.RegistryView]::Registry64)
            $key = $base.OpenSubKey('SOFTWARE\Glide\Installer')
            if (-not $key) { return $null }
            $dir = [string]$key.GetValue('InstallDir')
            $key.Close()
            if ($dir -and (Test-Path -LiteralPath (Join-Path $dir $ExeName))) { return $dir.TrimEnd('\') }
        } catch { }
        return $null
    }

    function Show-MsiInstall([string]$MsiDir) {
        Info "Glide is installed for all users in $MsiDir (the Glide MSI, usually deployed by your"
        Info 'organization). This script leaves that installation alone and does not add a second copy.'
        Info 'Start it from the Start menu (Glide Viewer). Update it with a newer MSI; remove it in'
        Info 'Settings -> Apps -> Glide, or ask your IT department.'
    }

    # Where an existing per-user viewer lives: a running one, a firewall rule, a shortcut, the
    # sign-in entry, or the default. The MSI's folder doesn't count (that copy is the MSI's to
    # update or remove), nor do Downloads, temp folders or a cargo build folder (target\release,
    # target\debug): the viewer shouldn't live there (docs/INSTALL.md).
    function Find-InstallDir([string]$MsiDir) {
        $candidates = @()
        foreach ($proc in @(Get-Process -Name 'glide-client', 'glide-host' -ErrorAction SilentlyContinue)) {
            try { if ($proc.Path) { $candidates += $proc.Path } } catch { }
        }
        $candidates += @(Get-GlideRules | ForEach-Object { $_.Program } | Select-Object -Unique)
        foreach ($s in @($StartMenu, $Startup)) {
            $info = Get-ShortcutInfo $s
            if ($info -and $info.Target) { $candidates += $info.Target }
        }
        $runExe = Get-RunExe
        if ($runExe) { $candidates += $runExe }
        $avoid = @((Join-Path $env:USERPROFILE 'Downloads'), [IO.Path]::GetTempPath())
        foreach ($c in $candidates) {
            if (-not $c) { continue }
            try { if (-not (Test-Path -LiteralPath $c -PathType Leaf)) { continue } } catch { continue }
            $folder = [IO.Path]::GetDirectoryName($c)
            if ($MsiDir -and (Test-SamePath $folder $MsiDir)) { continue }
            if (@($avoid | Where-Object { Test-UnderFolder $folder $_ }).Count -gt 0) { continue }
            if ($folder -match '\\target\\(?:[^\\]+\\)?(?:release|debug)$') { continue }
            return $folder
        }
        return (Join-Path $env:LOCALAPPDATA 'Glide')
    }

    # Glide processes started from $Folder in this Windows session. Others (another folder, such
    # as the MSI's, or another user's session) are left alone; their Path can't be read anyway
    # when they belong to someone else.
    function Get-GlideProcesses([string]$Folder) {
        $session = (Get-Process -Id $PID).SessionId
        @(Get-Process -Name 'glide-client', 'glide-host' -ErrorAction SilentlyContinue | Where-Object {
            $path = $null
            try { $path = $_.Path } catch { }
            $_.SessionId -eq $session -and $path -and (Test-SamePath ([IO.Path]::GetDirectoryName($path)) $Folder)
        })
    }

    function Stop-Viewer([string]$Folder) {
        # glide-host.exe (control this PC from a Mac) ships in the same zip and folder.
        $procs = @(Get-GlideProcesses $Folder)
        # Started again after the update (Restart-Host), so a Mac can still reach this PC.
        $script:HostWasRunning = @($procs | Where-Object { $_.ProcessName -eq 'glide-host' }).Count -gt 0
        if ($procs.Count -eq 0) { return $true }
        Info 'Glide is running from this folder (the viewer or glide-host.exe). It has to close to be replaced.'
        if (-not (Confirm 'Close it now?' $true)) { return $false }
        foreach ($proc in $procs) {
            try { $proc.Kill() } catch { }   # already gone, or not ours to stop
        }
        foreach ($proc in $procs) {
            try { [void]$proc.WaitForExit(10000) } catch { }
        }
        if (@(Get-GlideProcesses $Folder).Count -gt 0) {
            Warn 'Glide is still running from this folder.'
            return $false
        }
        Ok 'closed Glide'
        return $true
    }

    # glide-host.exe was running before the update: start the new one the same way a Startup
    # shortcut does (no arguments, no console). Not from an elevated installer: glide-host
    # refuses to run as administrator, so it would only show that refusal.
    function Restart-Host([string]$HostExe) {
        if (-not (Test-Path -LiteralPath $HostExe -PathType Leaf)) { return }
        $principal = New-Object Security.Principal.WindowsPrincipal([Security.Principal.WindowsIdentity]::GetCurrent())
        if ($principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
            Warn 'Glide Host was running. Start it again from the Start menu or sign out and in (it does not run as administrator).'
            return
        }
        try {
            Start-Exe $HostExe -Hidden
            Ok 'started Glide Host again (it was running), so your Mac can still connect'
        } catch {
            Warn "Glide Host was running but could not be started again: $($_.Exception.Message)"
        }
    }

    function Get-LocalAddress {
        try {
            Get-NetIPConfiguration -ErrorAction Stop |
                Where-Object { $_.IPv4DefaultGateway -and $_.NetAdapter.Status -eq 'Up' } |
                ForEach-Object { $_.IPv4Address.IPAddress } | Select-Object -First 1
        } catch { $null }
    }

    # Let the Mac in through Windows Firewall, for each program in $Items (Exe, Rule, Port,
    # Label): check its rules, and offer one elevated step that, per program,
    #   - removes local rules for the same file name at another path (an earlier install folder),
    #   - removes local inbound Block rules for it (Windows adds them when its own prompt is
    #     cancelled; Block beats Allow),
    #   - replaces its own named Allow rule: TCP on the port, Private and Domain networks.
    # Rules are matched by program, never by display name alone, and only the local store
    # (PersistentStore) is changed: rules from Group Policy stay as the organization set them.
    # The remote address is not limited by default, so Tailscale peers (100.64.0.0/10) can connect.
    # Public networks stay closed, with one exception: when the Tailscale adapter is in the Public
    # profile, it offers a second rule ("<rule> (Tailscale)") for Public networks that only applies
    # on that adapter and only to tailnet addresses (docs/TAILSCALE.md).
    function Set-FirewallRules([object[]]$Items) {
        $rules = Get-GlideRules
        $needed = Get-NeededProfiles
        $tsAlias = Get-PublicTailscaleAlias
        try {
            $public = @(Get-NetConnectionProfile -ErrorAction Stop | Where-Object { "$($_.NetworkCategory)" -eq 'Public' -and $_.InterfaceAlias -ne $tsAlias })
            if ($public.Count -gt 0) {
                Warn 'This network is set to Public in Windows. Rules for Private networks do not apply there:'
                Warn 'set it to Private (Settings -> Network) if the Mac should connect to this PC.'
            }
        } catch { }
        if ($tsAlias) {
            Warn "Windows put the Tailscale adapter ($tsAlias) in the Public network profile, so rules for Private"
            Warn 'networks do not apply to it: a Mac connecting over Tailscale would be refused.'
        }
        $todoTs = @()
        $todo = @()
        $stale = 0
        foreach ($item in $Items) {
            $name = [IO.Path]::GetFileName($item.Exe)
            $mine = @($rules | Where-Object { $_.Enabled -and (Test-SamePath $_.Program $item.Exe) })
            # Only Block rules that catch TCP on the port matter: Windows' cancelled prompt also
            # leaves a UDP one, which Glide doesn't use.
            $blocking = @($mine | Where-Object { $_.Action -eq 'Block' -and (Test-RulePort $_ $item.Port) })
            $allowing = @($mine | Where-Object { $_.Action -eq 'Allow' -and (Test-RulePort $_ $item.Port) })
            $covered = @($needed | Where-Object {
                $need = $_
                @($allowing | Where-Object { $_.Profile -eq 'Any' -or (($_.Profile -split ',\s*') -contains $need) }).Count -gt 0
            })
            $stale += @($rules | Where-Object {
                $_.Local -and ([IO.Path]::GetFileName($_.Program) -eq $name) -and -not (Test-SamePath $_.Program $item.Exe)
            }).Count
            if ($blocking.Count -gt 0) {
                Warn "Windows Firewall blocks $($item.Label): $(($blocking | ForEach-Object { $_.DisplayName } | Select-Object -Unique) -join ', ')"
                if (@($blocking | Where-Object { -not $_.Local }).Count -gt 0) {
                    Warn 'Some of these come from your organization (Group Policy); this script cannot remove them.'
                }
            }
            if ($blocking.Count -eq 0 -and $covered.Count -eq $needed.Count) {
                Ok "a Windows Firewall rule already lets the Mac reach $($item.Label) on TCP $($item.Port) ($($needed -join ', ') networks)"
            } else {
                $todo += $item
            }
            # Any rule that already allows Public networks (perhaps the user's own) covers Tailscale.
            if ($tsAlias -and @($allowing | Where-Object { $_.Profile -eq 'Any' -or (($_.Profile -split ',\s*') -contains 'Public') }).Count -eq 0) {
                $todoTs += $item
            }
        }
        if ($todo.Count -eq 0 -and $todoTs.Count -eq 0 -and $stale -eq 0) { return }
        if (-not $Interactive) {
            Info 'No firewall rules added (-Yes). Windows asks on the first connection from the Mac.'
            if ($todoTs.Count -gt 0) {
                Info "For Tailscale: run this script without -Yes to add a rule for the Tailscale adapter only, or set"
                Info "that network to Private (Set-NetConnectionProfile -InterfaceAlias $(Quote $tsAlias) -NetworkCategory Private, as administrator)."
            }
            return
        }
        Info 'Windows Firewall has to let the Mac in. Changing it needs administrator rights (Windows asks).'
        # Only what is missing: a rule that already admits the Mac (perhaps narrowed to its IP by
        # the user) is left as it is.
        $what = @($todo | ForEach-Object { "$($_.Label) (TCP $($_.Port))" }) -join ' and '
        $parts = @()
        if ($todo.Count -gt 0) { $parts += "Allow $what on Private and Domain networks" }
        if ($todoTs.Count -gt 0) {
            $whatTs = @($todoTs | ForEach-Object { "$($_.Label) (TCP $($_.Port))" }) -join ' and '
            $parts += "allow $whatTs on the Tailscale adapter from tailnet addresses ($($TailnetRanges -join ', '))"
        }
        if ($stale -gt 0) { $parts += "remove $stale old rule(s) for Glide in other folders" }
        $question = $parts -join ', and '
        if ($todo.Count -eq 0) { $question = $question.Substring(0, 1).ToUpper() + $question.Substring(1) }
        if ($todoTs.Count -gt 0) { Info "The Tailscale rule applies only on the $tsAlias adapter (Public profile) and only to tailnet addresses." }
        if (-not (Confirm "${question}?" $true)) {
            Info 'No firewall rules. Windows asks on the first connection from the Mac instead.'
            return
        }
        $remoteList = @()
        if ($todo.Count -gt 0 -or $todoTs.Count -gt 0) {
            $remote = Ask "Only allow the Mac's IP address? (Enter for any address)" ''
            $remoteList = @($remote -split '[,\s]+' | Where-Object { $_ })
        }
        # The Tailscale rule: tailnet addresses only (those of the Mac's addresses given, if any).
        $tsRemote = $TailnetRanges
        if ($remoteList.Count -gt 0) {
            $tsRemote = @($remoteList | Where-Object { Test-TailnetAddress $_ })
            if ($todoTs.Count -gt 0 -and $tsRemote.Count -eq 0) {
                Info 'None of those addresses is a Tailscale address: no rule for the Tailscale adapter.'
                $todoTs = @()
            }
        }
        # All programs in the same elevated step, so Windows asks once.
        $cmd = ''
        foreach ($item in $Items) {
            $add = $todo -contains $item
            $addTs = $todoTs -contains $item
            $tsRule = "$($item.Rule) (Tailscale)"
            # Every program: rules for a copy in another folder go. A program getting a new rule
            # also loses its Block rules and its previous rule of the same name.
            $replaced = ''
            if ($add -or $addTs) { $replaced += " -or `$_.Action -eq 'Block'" }
            if ($add) { $replaced += " -or `$_.DisplayName -eq $(Quote $item.Rule)" }
            if ($addTs) { $replaced += " -or `$_.DisplayName -eq $(Quote $tsRule)" }
            $cmd += "`$p = $(Quote $item.Exe); `$n = $(Quote ('*\' + [IO.Path]::GetFileName($item.Exe))); " +
                "foreach (`$f in @(Get-NetFirewallApplicationFilter -PolicyStore PersistentStore -ErrorAction SilentlyContinue | Where-Object { `$_.Program -like `$n })) { " +
                "`$same = [string]::Equals([Environment]::ExpandEnvironmentVariables(`$f.Program), `$p, [StringComparison]::OrdinalIgnoreCase); " +
                "`$f | Get-NetFirewallRule -ErrorAction SilentlyContinue | Where-Object { `$_.Direction -eq 'Inbound' -and (-not `$same$replaced) } | Remove-NetFirewallRule -ErrorAction Continue }; "
            if ($addTs) {
                $cmd += "New-NetFirewallRule -PolicyStore PersistentStore -DisplayName $(Quote $tsRule) -Direction Inbound -Program `$p -Protocol TCP -LocalPort $($item.Port) -Action Allow -Profile Public -InterfaceAlias $(Quote $tsAlias)" +
                    ' -RemoteAddress @(' + (($tsRemote | ForEach-Object { Quote $_ }) -join ', ') + ') | Out-Null; '
            }
            if (-not $add) { continue }
            $cmd += "New-NetFirewallRule -PolicyStore PersistentStore -DisplayName $(Quote $item.Rule) -Direction Inbound -Program `$p -Protocol TCP -LocalPort $($item.Port) -Action Allow -Profile Private,Domain"
            if ($remoteList.Count -gt 0) { $cmd += ' -RemoteAddress @(' + (($remoteList | ForEach-Object { Quote $_ }) -join ', ') + ')' }
            $cmd += ' | Out-Null; '
        }
        try {
            $code = Invoke-Elevated $cmd
            if ($code -eq 0) {
                if ($todo.Count -gt 0) { Ok "added the firewall rules: $(($todo | ForEach-Object { $_.Rule }) -join ', ')" }
                if ($todoTs.Count -gt 0) { Ok "added the firewall rules for the Tailscale adapter: $(($todoTs | ForEach-Object { "$($_.Rule) (Tailscale)" }) -join ', ')" }
                if ($stale -gt 0) { Ok "removed $stale old firewall rule(s)" }
            } else { Warn "the firewall command failed (exit $code)" }
        } catch {
            Warn 'no firewall rules (administrator rights declined). Windows asks on the first connection instead.'
        }
    }

    function Install-Viewer {
        Write-Host 'Glide viewer setup' -NoNewline; Write-Host " ($Repo)" -ForegroundColor DarkGray

        $msiDir = Get-MsiInstallDir
        if ($msiDir) {
            Step 'Glide is already installed for all users'
            Show-MsiInstall $msiDir
            return
        }

        if (-not [Environment]::Is64BitOperatingSystem) { throw 'the Glide viewer needs 64-bit Windows 10 or 11.' }
        if ($env:PROCESSOR_ARCHITECTURE -eq 'ARM64' -or $env:PROCESSOR_ARCHITEW6432 -eq 'ARM64') {
            Warn 'This PC has an ARM processor: the x64 viewer runs under emulation and is untested there.'
        }
        # TLS 1.2 for GitHub, for this run only: the caller's session gets its setting back.
        $savedProtocol = [Net.ServicePointManager]::SecurityProtocol
        $tmp = Join-Path ([IO.Path]::GetTempPath()) ("glide-" + [Guid]::NewGuid().ToString('N'))
        try {
            [Net.ServicePointManager]::SecurityProtocol = $savedProtocol -bor [Net.SecurityProtocolType]::Tls12
            [void][IO.Directory]::CreateDirectory($tmp)
            # 1. Get the zip.
            if ($Zip) {
                $zipPath = Resolve-InstallPath $Zip
                Step "Using $zipPath"
                if (-not (Test-Path -LiteralPath $zipPath -PathType Leaf)) { throw "$zipPath not found" }
                $source = $zipPath
            } else {
                Step 'Downloading the Glide viewer'
                $ver = $Version
                if (-not $ver) {
                    $release = Invoke-RestMethod -Uri "https://api.github.com/repos/$Repo/releases/latest" -UserAgent 'glide-installer'
                    $ver = $release.tag_name
                }
                $ver = $ver.TrimStart('v')
                $name = "Glide-Viewer-$ver-windows-x64.zip"
                $base = "https://github.com/$Repo/releases/download/v$ver"
                Get-Download "$base/SHA256SUMS" (Join-Path $tmp 'SHA256SUMS')
                $want = Get-Content -LiteralPath (Join-Path $tmp 'SHA256SUMS') | ForEach-Object {
                    $parts = $_ -split '\s+', 2
                    if ($parts.Count -eq 2 -and $parts[1].TrimStart('*') -eq $name) { $parts[0] }
                } | Select-Object -First 1
                if (-not $want) { throw "release v$ver has no $name" }
                Info "release v${ver}: $name"
                $zipPath = Join-Path $tmp $name
                Get-Download "$base/$name" $zipPath
                $got = (Get-FileHash -LiteralPath $zipPath -Algorithm SHA256).Hash
                if ($got -ne $want.ToUpperInvariant()) { throw "checksum mismatch for $name (expected $want, got $got). Not installing." }
                Ok 'checksum matches SHA256SUMS'
                $source = "release v$ver"
            }
            Expand-Archive -LiteralPath $zipPath -DestinationPath (Join-Path $tmp 'unzip') -Force
            $newExe = Get-ChildItem -LiteralPath (Join-Path $tmp 'unzip') -Recurse -Filter $ExeName | Select-Object -First 1
            if (-not $newExe) { throw "the zip holds no $ExeName" }

            # 2. Where to put it.
            Step 'Installing'
            if ($Dir) {
                $target = Resolve-InstallPath $Dir
            } else {
                $target = Find-InstallDir $msiDir
                Info 'Keep the viewer in one folder: Windows Firewall rules are tied to the path of the exe.'
                while ($true) {
                    $answer = Ask 'Install folder:' $target
                    try { $target = Resolve-InstallPath $answer; break } catch {
                        if (-not $Interactive) { throw }
                        Warn "'$answer' is not a folder path: $($_.Exception.Message)"
                    }
                }
            }
            $exe = Join-Path $target $ExeName
            $hostExe = Join-Path $target $HostExeName
            $old = Get-ExeVersion $exe
            if (-not (Stop-Viewer $target)) { throw 'the viewer is still running; close it and run this again' }
            [void][IO.Directory]::CreateDirectory($target)
            $files = @(Get-ChildItem -LiteralPath $newExe.DirectoryName -File)
            foreach ($f in $files) {
                $dest = Join-Path $target $f.Name
                [IO.File]::Copy($f.FullName, $dest, $true)
                # Only the files just copied: no "Windows protected your PC" prompt for them.
                Unblock-File -LiteralPath $dest
            }
            $new = Get-ExeVersion $exe
            if ($old) { Ok "updated $old -> $new" } else { Ok "installed $new ($source)" }
            Info $exe
            if ($script:HostWasRunning) { Restart-Host $hostExe }

            # 3. The connection, saved in the viewer's settings (the viewer's setup window edits
            # the same two values: "host" and "accept_incoming").
            $config = Read-ViewerConfig
            # Older versions of this script put the Mac's address (or --listen) on the shortcut.
            $legacy = ''
            $existing = Get-ShortcutInfo $StartMenu
            if ($existing -and $existing.Arguments -and $existing.Arguments.Trim() -notmatch '^-') { $legacy = ($existing.Arguments.Trim() -split '\s+')[0] }
            $savedHost = [string](Get-ConfigValue $config 'host')
            $currentHost = if ($savedHost.Trim()) { $savedHost.Trim() } else { $legacy }
            $savedAccept = Get-ConfigValue $config 'accept_incoming'
            $currentAccept = if ($savedAccept -is [bool]) { $savedAccept } else { $true }
            $listenPort = $Port
            $savedPort = (Get-ConfigValue $config 'listen_port') -as [int]
            if ($savedPort -gt 0 -and $savedPort -le 65535) { $listenPort = $savedPort }

            $lanOff = Test-LanModeDisabled
            $macAddress = $currentHost
            $accept = $currentAccept
            if ($Mac) {
                $macAddress = $Mac.Trim()
                $accept = -not $NoListen
            } elseif ($Listen) {
                $macAddress = ''
            } elseif ($NoListen) {
                if (-not $currentHost) { throw "-NoListen needs the Mac's address (-Mac)" }
                $accept = $false
            } elseif ($Interactive) {
                Step 'Connecting to the Mac'
                Info "The viewer dials the Mac when it knows the Mac's address, and can also let the Mac"
                Info 'connect to this PC. One direction that your network allows is enough.'
                $question = if ($currentHost) { "The Mac's address (name or IP, optionally :port; - for none):" } else { "The Mac's address (optional; name or IP, optionally :port):" }
                while ($true) {
                    $answer = Ask $question $currentHost
                    $macAddress = if ($answer -eq '-') { '' } else { $answer }
                    if ($macAddress -notmatch '[\s/\\]') { break }
                    Warn "'$macAddress' is not an address: use the Mac's IP address or name, for example 192.168.1.50"
                }
                if ($macAddress -and -not $lanOff) {
                    $accept = Confirm 'Also let the Mac connect to this PC (needs a Windows Firewall rule)?' $currentAccept
                }
            }
            if ($macAddress -match '[\s/\\]') { throw "'$macAddress' is not an address: use the Mac's IP address or name, for example 192.168.1.50" }
            if (-not $macAddress) { $accept = $true }   # without the address the viewer can only wait for the Mac
            if ($lanOff) {
                # The viewer refuses LAN connections then: it doesn't listen, and no firewall rules.
                $accept = $false
                Warn 'Your organization turned LAN connections off (DisableLANMode policy): the viewer does not'
                Warn 'listen for the Mac, and no Windows Firewall rules are added. Connections go through Glide Cloud.'
            }

            Set-ConfigValue $config 'host' $(if ($macAddress) { $macAddress } else { $null })
            Set-ConfigValue $config 'accept_incoming' ([bool]$accept)
            Save-ViewerConfig $config
            Ok "saved in $ConfigFile"

            if ($macAddress) {
                Ok "the viewer dials the Mac at $macAddress"
                $hp = Split-HostPort $macAddress
                if (Test-Port $hp[0] $hp[1]) {
                    Ok "the Mac answers on port $($hp[1])"
                } elseif ($accept) {
                    Info "Nothing answers at $($hp[0]):$($hp[1]) yet. The viewer keeps trying, and the Mac can connect to this PC."
                } else {
                    Warn "nothing answers at $($hp[0]):$($hp[1]) yet. Is Glide Host running on the Mac (menu bar icon)?"
                    Warn 'The viewer keeps retrying, so it connects once the host is reachable.'
                }
            }
            if ($accept) {
                if ($macAddress) { Ok "the viewer also listens on port $listenPort, so the Mac can connect to this PC" }
                else { Ok "the viewer waits for the Mac to connect on port $listenPort" }
                $ip = Get-LocalAddress
                Info ("If only the Mac can reach this PC, enter this PC's address in Glide Host's setup window on the Mac" + $(if ($ip) { ": $ip" } else { '.' }))
            } elseif (-not $lanOff) {
                Ok 'the viewer only dials; it does not listen'
            }
            # Firewall rules: the viewer's when it listens, glide-host.exe's (a Mac controls this
            # PC) whenever it was installed; none when the policy turns LAN connections off.
            if (-not $lanOff) {
                $fwItems = @()
                if ($accept) { $fwItems += [pscustomobject]@{ Exe = $exe; Rule = $FirewallRule; Port = $listenPort; Label = 'the viewer' } }
                if (Test-Path -LiteralPath $hostExe -PathType Leaf) {
                    $fwItems += [pscustomobject]@{ Exe = $hostExe; Rule = $HostFirewallRule; Port = (Get-HostPort); Label = 'glide-host.exe' }
                }
                if ($fwItems.Count -gt 0) { Set-FirewallRules $fwItems }
            }

            # 4. Shortcut (no arguments) and sign-in entry (--startup: opens without connecting).
            Set-Shortcut $StartMenu $exe
            Ok 'Start menu: Glide Viewer'
            # Unattended (-Yes), the sign-in entry stays as it is; asked, a listening viewer suggests it.
            $autostartNow = Get-Autostart
            $autostartDefault = if ($Interactive) { $autostartNow -or $accept } else { $autostartNow }
            if (Confirm 'Open the viewer when you sign in to Windows? (It waits for you to click Connect.)' $autostartDefault) {
                Set-Autostart $true $exe
                Ok 'opens at sign-in, without connecting until you click Connect'
            } elseif ($autostartNow) {
                Set-Autostart $false $exe
                Ok 'no longer starts at sign-in'
            }

            # 5. Start it; pairing happens in the viewer.
            if (-not $NoLaunch -and $Interactive -and (Confirm 'Start the viewer now?' $true)) {
                # Without the Mac's address, --listen says what the settings say; started without
                # arguments, a viewer that isn't paired yet would open its setup window first.
                if ($macAddress -or $lanOff) { Start-Exe $exe }
                else { Start-Exe $exe "--listen $listenPort" }
                Ok 'started'
                Info 'First connection: the PC and the Mac both show a 6-digit code. If they match,'
                Info 'confirm on both. On the Mac: menu bar -> Glide -> Pair New Viewer... (or glide-setup).'
            }

            Write-Host ''
            Write-Host "Glide viewer is set up." -ForegroundColor Green
            Info "Viewer:   $exe"
            Info "Settings: $ConfigFile (Glide menu or tray icon -> Set up...)"
            Info 'Run this installer again to update or change the connection.'
        } finally {
            [Net.ServicePointManager]::SecurityProtocol = $savedProtocol
            Remove-Item -LiteralPath $tmp -Recurse -Force -ErrorAction SilentlyContinue
        }
    }

    function Uninstall-Viewer {
        Step 'Uninstalling the Glide viewer'
        # The per-user copy only: an MSI install (all users) is the MSI's to remove, and its folder
        # is never picked here, so a per-user copy next to it can still be removed.
        $msiDir = Get-MsiInstallDir
        $target = if ($Dir) { Resolve-InstallPath $Dir } else { Find-InstallDir $msiDir }
        if ($msiDir -and (Test-SamePath $target $msiDir)) {
            Show-MsiInstall $msiDir
            return
        }
        if (-not (Stop-Viewer $target)) { throw 'the viewer is still running' }
        $exe = Join-Path $target $ExeName
        $hostExe = Join-Path $target $HostExeName
        if (Test-Path -LiteralPath $exe) {
            Remove-Item -LiteralPath $exe -Force
            Remove-Item -LiteralPath $hostExe -Force -ErrorAction SilentlyContinue
            # The zip's text files, but only if they are ours (the folder may hold other files).
            $readme = Join-Path $target 'README.txt'
            if ((Test-Path -LiteralPath $readme) -and ((Get-Content -LiteralPath $readme -TotalCount 1) -like 'Glide viewer*')) {
                Remove-Item -LiteralPath $readme -Force
                Remove-Item -LiteralPath (Join-Path $target 'LICENSE.txt') -Force -ErrorAction SilentlyContinue
            }
            if (-not (Get-ChildItem -LiteralPath $target -Force)) { Remove-Item -LiteralPath $target -Force }
            Ok "removed $exe"
        } else {
            Info "no viewer in $target"
        }
        foreach ($s in @($StartMenu, $Startup)) { if (Test-Path -LiteralPath $s) { Remove-Item -LiteralPath $s -Force; Ok "removed $s" } }
        $runExe = Get-RunExe
        if ($runExe -and -not ($msiDir -and (Test-UnderFolder $runExe $msiDir))) { Set-Autostart $false $exe; Ok 'removed the sign-in entry' }
        $left = @(Get-GlideRules | Where-Object { $_.Local -and ((Test-SamePath $_.Program $exe) -or (Test-SamePath $_.Program $hostExe)) })
        foreach ($program in @($left | ForEach-Object { $_.Program } | Select-Object -Unique)) {
            $names = ($left | Where-Object { $_.Program -eq $program } | ForEach-Object { $_.DisplayName } | Select-Object -Unique) -join ', '
            Info "Firewall rules still name $program ($names). Remove them in an administrator PowerShell with:"
            Info "  Get-NetFirewallApplicationFilter -PolicyStore PersistentStore | Where-Object { `$_.Program -eq $(Quote $program) } | Get-NetFirewallRule | Remove-NetFirewallRule"
        }
        if ($Purge) {
            Remove-Item -LiteralPath $ConfigDir -Recurse -Force -ErrorAction SilentlyContinue
            Ok "removed $ConfigDir (settings, this PC's key, the pairing)"
            if ($msiDir) { Info 'The all-users installation uses the same settings folder; it starts unpaired now.' }
        } else {
            Info "kept $ConfigDir (-Purge removes it)"
        }
        if ($msiDir) {
            Info "Glide is also installed for all users in $msiDir; that copy stays (Settings -> Apps -> Glide)."
        }
    }

    try {
        if ($Mac -and $Listen) { throw '-Mac and -Listen exclude each other' }
        if ($NoListen -and $Listen) { throw '-NoListen and -Listen exclude each other' }
        if ($Uninstall) { Uninstall-Viewer } else { Install-Viewer }
    } catch {
        Write-Host ''
        Write-Host "error: $($_.Exception.Message)" -ForegroundColor Red
    }
} @args
