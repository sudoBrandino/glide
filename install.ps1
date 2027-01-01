<#
Glide installer and setup assistant for Windows 10/11 (x64).

  irm https://raw.githubusercontent.com/sudoBrandino/glide/main/install.ps1 | iex

It downloads the latest release (Glide-<version>-windows-x64.zip), checks it against SHA256SUMS,
installs Glide.exe (in the folder an existing Glide already uses, so firewall rules keep
applying; glide-client.exe and glide-host.exe come along, they only start Glide.exe for old
shortcuts and scripts), asks for the Mac's address, saves it in Glide's settings
(%APPDATA%\Glide\config.json), offers Windows Firewall rules for Glide.exe, adds a Start menu
shortcut, optionally opens Glide at sign-in, and starts it. Run it again to update. No
administrator rights are needed except for the optional firewall rules, which ask for them
separately.

Glide.exe is one app: its window lists your computers (Connect opens a window per computer), and
This computer -> "Allow this computer to be controlled" lets a paired Mac control this PC. The
first time the new Glide starts, it takes over a 0.7 setup: the "Glide Viewer" and "Glide Host"
sign-in entries become one ("Glide"), and control of this PC stays on if Glide Host started at
sign-in or had paired Macs. Settings, keys, pairings and ports stay as they are.

If Glide was installed for all users with the MSI (Glide-<version>-windows-x64.msi, usually by an
organization: docs/DEPLOYMENT.md), this script steps aside: it neither installs a second copy nor
removes that one. Update or remove it with the MSI (Settings -> Apps, or msiexec).

Glide dials the Mac at its address. With reverse connect (a computer's Advanced option, off for
new computers; -Reverse here) it also listens on TCP port 7420 so the Mac can connect to this PC.
When this computer can be controlled, Glide listens on TCP port 7421 ("port" in
%APPDATA%\Glide\host.json). With the DisableLANMode policy (HKLM or HKCU
SOFTWARE\Policies\Glide) Glide doesn't listen and no firewall rules are offered.

Options, with the script saved to a file (.\install.ps1 -Mac 192.168.1.50) or in one line:
  & ([scriptblock]::Create((irm https://raw.githubusercontent.com/sudoBrandino/glide/main/install.ps1))) -Mac 192.168.1.50
  -Version X.Y.Z   install that release instead of the latest one
  -Zip PATH        install a trusted Glide release zip (no online checksum check)
  -Dir PATH        install folder (default: the current Glide folder, else %LOCALAPPDATA%\Glide)
  -Mac ADDRESS     the Mac's address: Glide dials it
  -Reverse         with -Mac: also let the Mac connect to this PC (reverse connect, TCP 7420)
  -NoListen        with -Mac: dial only (reverse connect off; the default for a new computer)
  -Listen          forget the Mac's address: Glide only waits for the Mac to connect
  -Yes             unattended: no questions, keep the connection settings unless -Mac or -Listen
                   says otherwise, no firewall rules, keep "Open Glide when I sign in" as it is.
                   Glide starts at the end as it does at sign-in: with its window if "Open Glide
                   when I sign in" is on, else without (-NoLaunch: not at all). Refuses to update
                   while a session is live (a Mac controlling this PC, or this PC controlling a
                   Mac) unless -Force
  -Force           with -Yes or -Uninstall: act even while a session is live (it disconnects)
  -NoLaunch        don't start Glide at the end
  -Uninstall       remove Glide, its shortcut and its sign-in entry; refuses while a session is
                   live unless -Force is given or confirmed interactively (-Purge also removes the
                   settings, this PC's keys and the pairings in %APPDATA%\Glide, and the logs)
#>

# Everything runs in a child scope, parameters included: with `irm | iex` this script runs inside
# the caller's session, so it must not change their variables or preferences or leave functions
# behind, and must never call `exit` there (that would close their PowerShell window); only when
# it runs as a file does an error end it with exit code 1. The options reach the block through
# @args, both when the script runs as a file and as a scriptblock.
& {
    param(
        [string]$Version,
        [string]$Zip,
        [string]$Dir,
        [string]$Mac,
        [switch]$Reverse,
        [switch]$NoListen,
        [switch]$Listen,
        [switch]$Yes,
        [switch]$Force,
        [switch]$NoLaunch,
        [switch]$Uninstall,
        [switch]$Purge
    )
    $ErrorActionPreference = 'Stop'
    $ProgressPreference = 'SilentlyContinue'   # Invoke-WebRequest is very slow with the progress bar
    if ([Environment]::OSVersion.Platform -ne 'Win32NT') {
        Write-Host 'error: this installs Glide for Windows. On the Mac, use install.sh (see docs/INSTALL.md).' -ForegroundColor Red
        return
    }
    $Repo = if ($env:GLIDE_REPO) { $env:GLIDE_REPO } else { 'sudoBrandino/glide' }
    $Port = 7420
    $HostPort = 7421
    $ExeName = 'Glide.exe'
    # The 0.7 programs: forwarders to Glide.exe now (same zip, same folder).
    $LegacyExeNames = @('glide-client.exe', 'glide-host.exe')
    $ProcessNames = @('Glide', 'glide-client', 'glide-host')
    $ShortcutName = 'Glide.lnk'
    # 0.7's Start menu entries; removed when they start this folder's programs.
    $OldShortcutNames = @('Glide Viewer.lnk', 'Glide Host.lnk', 'Glide Host - Pair New Mac.lnk')
    $FirewallRule = 'Glide'                      # TCP 7421, the same name the MSI and the app use
    $ReverseFirewallRule = 'Glide (reverse connect)'   # TCP 7420, while reverse connect is used
    $StartMenuDir = [Environment]::GetFolderPath('Programs')
    $StartMenu = Join-Path $StartMenuDir $ShortcutName
    # Older versions of this script started the viewer at sign-in with a Startup folder shortcut.
    # Glide.exe takes those over itself the first time it starts (app_migrate): left alone here.
    $Startup = Join-Path ([Environment]::GetFolderPath('Startup')) 'Glide Viewer.lnk'
    $RunKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\Run'
    $RunValue = 'Glide'
    $OldRunValue = 'Glide Viewer'
    $RunOnceKey = 'HKCU:\Software\Microsoft\Windows\CurrentVersion\RunOnce'
    $RunOnceValue = 'GlideUpdate'
    $ConfigDir = Join-Path $env:APPDATA 'Glide'
    $ConfigFile = Join-Path $ConfigDir 'config.json'
    $HostConfigFile = Join-Path $ConfigDir 'host.json'
    $state = @{ Step = 0; GlideWasRunning = $false; InstallLock = $null; EmptyFolder = $null }
    # No prompts without someone to answer them: -Yes, a session with no user (services, Intune's
    # system context), redirected input or powershell -NonInteractive all mean unattended.
    $Interactive = -not $Yes -and [Environment]::UserInteractive -and -not [Console]::IsInputRedirected -and
        -not ([Environment]::GetCommandLineArgs() | Where-Object { $_ -match '^-NonI' })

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
        for ($attempt = 1; $attempt -le 3; $attempt++) {
            try {
                if (-not $OutFile) {
                    return Invoke-RestMethod -Uri $Url -UserAgent 'glide-installer' -TimeoutSec 30
                }
                Invoke-WebRequest -Uri $Url -OutFile $OutFile -UseBasicParsing -UserAgent 'glide-installer' -TimeoutSec 180
                return
            } catch {
                $status = 0
                if ($_.Exception.PSObject.Properties['Response'] -and $_.Exception.Response) {
                    $status = [int]$_.Exception.Response.StatusCode
                }
                if ($attempt -eq 3 -or ($status -ge 400 -and $status -lt 500 -and $status -notin 408, 429)) {
                    throw "could not download $Url ($($_.Exception.Message)). Check the release and your connection, or use -Zip with a trusted release zip."
                }
                Warn "download failed for $Url. Retrying..."
                Start-Sleep -Seconds $attempt
            }
        }
    }

    function Get-ReleaseHash([string]$Manifest, [string]$Name) {
        $hashes = @(foreach ($line in [IO.File]::ReadLines($Manifest)) {
            $parts = $line.Trim() -split '\s+', 2
            if ($parts.Count -eq 2 -and $parts[1].TrimStart('*') -ceq $Name) { $parts[0] }
        })
        if ($hashes.Count -ne 1 -or $hashes[0] -notmatch '^[0-9a-f]{64}$') {
            throw "expected exactly one SHA-256 checksum for $Name in SHA256SUMS. Check the release or try again later."
        }
        return $hashes[0]
    }

    function Test-Port([string]$HostName, [int]$PortNumber) {
        $client = $null
        try {
            # Windows PowerShell's client is for IPv4 unless it is told otherwise.
            $client = if ($HostName.Contains(':')) { New-Object Net.Sockets.TcpClient ([Net.Sockets.AddressFamily]::InterNetworkV6) } else { New-Object Net.Sockets.TcpClient }
            $async = $client.BeginConnect($HostName, $PortNumber, $null, $null)
            if (-not $async.AsyncWaitHandle.WaitOne(3000)) { return $false }
            $client.EndConnect($async)
            return $true
        } catch { return $false } finally { if ($client) { $client.Close() } }
    }

    function Split-HostPort([string]$Address) {
        # As Glide reads it (parse_addr in windows/src/net.rs): an IPv6 address has a port only behind brackets.
        if ($Address -match '^\[(.+)\]:(\d+)$' -or $Address -match '^([^:]+):(\d+)$') { return @($Matches[1], [int]$Matches[2]) }
        return @(($Address -replace '[\[\]]', ''), $Port)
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

    # Read the resources embedded by windows/build.rs without starting a program that
    # happens to be in the chosen folder.
    function Get-ExeVersion([string]$Exe) {
        if (-not [IO.File]::Exists($Exe)) { return $null }
        $info = [Diagnostics.FileVersionInfo]::GetVersionInfo($Exe)
        if ($info.ProductName -eq 'Glide' -and $info.OriginalFilename -eq [IO.Path]::GetFileName($Exe)) {
            return $info.ProductVersion
        }
    }

    function Start-Exe([string]$Exe, [string]$Arguments = '') {
        $psi = New-Object Diagnostics.ProcessStartInfo
        $psi.FileName = $Exe
        $psi.Arguments = $Arguments
        $psi.WorkingDirectory = [IO.Path]::GetDirectoryName($Exe)
        $psi.UseShellExecute = $true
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

    # The port Glide listens on while this computer can be controlled: "port" in host.json, else 7421.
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
        $lnk.Description = 'Glide: control your Mac, and let your Mac control this PC'
        $lnk.Save()
    }

    # The exe a sign-in entry starts (the Run value holds it in double quotes, then its options),
    # or $null. -Name: "Glide", or 0.7's "Glide Viewer".
    function Get-RunExe([string]$Name = $RunValue) {
        try { $v = (Get-ItemProperty -Path $RunKey -Name $Name -ErrorAction Stop).$Name } catch { return $null }
        if ($v -match '^"([^"]+)"') { return $Matches[1] }
        return $v
    }

    # "Open Glide when I sign in": config "open_at_signin", else (before Glide.exe first ran) the
    # 0.7 viewer's sign-in entry.
    function Get-Autostart($Config) {
        $v = Get-ConfigValue $Config 'open_at_signin'
        if ($v -is [bool]) { return $v }
        return [bool](Get-RunExe) -or [bool](Get-RunExe $OldRunValue) -or (Test-Path -LiteralPath $Startup)
    }

    # Saved in config.json; the HKCU Run value "Glide" (Glide.exe --background) is added now when
    # on. Glide.exe keeps that entry in step with its settings each time it starts: it stays while
    # "Allow this computer to be controlled" is on, whatever this says.
    function Set-Autostart([bool]$On, [string]$Exe) {
        $config = Read-ViewerConfig
        Set-ConfigValue $config 'open_at_signin' $On
        [void](Save-ViewerConfig $config)
        if ($On) {
            New-ItemProperty -Path $RunKey -Name $RunValue -Value ('"' + $Exe + '" --background') -PropertyType String -Force | Out-Null
        }
    }

    # Remember the snapshot while questions are asked. Never reset an unreadable
    # settings file (it may hold pairings that this PowerShell cannot parse).
    function Read-ViewerConfig {
        $state.ConfigText = $null
        if (-not (Test-Path -LiteralPath $ConfigFile)) { return [pscustomobject]@{ version = 1 } }
        try {
            $state.ConfigText = [IO.File]::ReadAllText($ConfigFile)
            if (-not $state.ConfigText.TrimStart().StartsWith('{')) { throw 'expected a JSON object' }
            $obj = ConvertFrom-JsonText $state.ConfigText
            if ($obj -isnot [Management.Automation.PSCustomObject]) { throw 'expected a JSON object' }
            return $obj
        } catch { throw "cannot read $ConfigFile. Settings were left in place. $($_.Exception.Message)" }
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
    # Written only when the settings differ from the file's (compared as JSON values, not as
    # text), with the file's own line endings (LF, as the viewer writes them, for a new file).
    function Save-ViewerConfig($Config) {
        [void][IO.Directory]::CreateDirectory($ConfigDir)
        # This installer also writes config.json. Keep each identity object intact
        # while any address still has the key, just as the viewer does.
        if ($Config.PSObject.Properties['identityKeys']) {
            $keys = $Config.identityKeys
            $bad = "Invalid identityKeys in $ConfigFile. Settings were left in place."
            if ($keys -isnot [Management.Automation.PSCustomObject]) { throw $bad }
            $paired = @{}
            if ($Config.PSObject.Properties['pinned_hosts'] -and $null -ne $Config.pinned_hosts) {
                foreach ($pin in $Config.pinned_hosts.PSObject.Properties) {
                    if ($pin.Value.key -is [string]) { $paired[$pin.Value.key.Trim()] = $true }
                }
            }
            foreach ($item in @($keys.PSObject.Properties)) {
                $entry = $item.Value
                if ($item.Name -notmatch '\A[0-9A-Fa-f]{64}\z' -or $entry.mldsa65 -isnot [string] -or
                    $entry.mldsa65 -notmatch '\A[0-9A-Fa-f]{64}\z' -or $entry.required -isnot [bool]) { throw $bad }
                if (-not $paired.ContainsKey($item.Name)) { $keys.PSObject.Properties.Remove($item.Name) }
            }
            if (@($keys.PSObject.Properties).Count -eq 0) { $Config.PSObject.Properties.Remove('identityKeys') }
        }
        $json = (ConvertTo-Json -InputObject $Config -Depth 32) -replace "`r`n", "`n"
        $lock = $null
        try { $lock = Lock-ViewerConfig } catch { throw "cannot lock $ConfigFile. Close Glide and retry. $($_.Exception.Message)" }
        try {
            $oldText = $null
            if (Test-Path -LiteralPath $ConfigFile) {
                $oldText = [IO.File]::ReadAllText($ConfigFile)
            }
            if ($oldText -cne $state.ConfigText) { throw "$ConfigFile changed during setup. Kept the newer settings. Run setup again." }
            if ($null -ne $oldText) {
                $same = $false
                try {
                    $oldJson = ConvertTo-Json -InputObject (ConvertFrom-JsonText $oldText) -Depth 32 -Compress
                    $same = $oldJson -ceq (ConvertTo-Json -InputObject $Config -Depth 32 -Compress)
                } catch { }
                if ($same) { return $false }
                if ($oldText.Contains("`r`n")) { $json = $json -replace "`n", "`r`n" }
            }
            $newline = if ($json.Contains("`r`n")) { "`r`n" } else { "`n" }
            $tmpFile = "$ConfigFile.$([Guid]::NewGuid().ToString('N')).tmp"
            try {
                [IO.File]::WriteAllText($tmpFile, $json + $newline, (New-Object Text.UTF8Encoding $false))
                if ($null -eq $oldText) { [IO.File]::Move($tmpFile, $ConfigFile) }
                else { [IO.File]::Replace($tmpFile, $ConfigFile, [NullString]::Value) }
                $state.ConfigText = $json + $newline
            } finally { [IO.File]::Delete($tmpFile) }
            return $true
        } finally {
            if ($lock) {
                try { $lock.Unlock(0, [long]::MaxValue) } catch { }
                $lock.Dispose()
            }
        }
    }

    # Inbound firewall rules for Glide.exe and the 0.7 programs, at any path, from every store
    # (local and Group Policy). Reading them needs no elevation; it takes a few seconds, so
    # callers read them once.
    function Get-GlideRules {
        $names = @($ExeName) + $LegacyExeNames
        try {
            @(Get-NetFirewallApplicationFilter -ErrorAction Stop |
                Where-Object { $p = $_.Program; @($names | Where-Object { $p -like "*\$_" }).Count -gt 0 } |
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

    # The MSI owns this folder even if a file is missing or being replaced. Read the
    # 64-bit registry view even in a 32-bit PowerShell.
    function Get-MsiInstallDir {
        $base = $key = $null
        try {
            $base = [Microsoft.Win32.RegistryKey]::OpenBaseKey([Microsoft.Win32.RegistryHive]::LocalMachine, [Microsoft.Win32.RegistryView]::Registry64)
            $key = $base.OpenSubKey('SOFTWARE\Glide\Installer')
            if (-not $key) { return $null }
            $dir = [string]$key.GetValue('InstallDir')
            if ($dir) { return $dir.TrimEnd('\') }
        } catch {
            throw "cannot check for an all-users Glide installation: $($_.Exception.Message)"
        } finally {
            if ($key) { $key.Dispose() }
            if ($base) { $base.Dispose() }
        }
    }

    function Show-MsiInstall([string]$MsiDir) {
        Info "Glide is installed for all users in $MsiDir (the Glide MSI, usually deployed by your"
        Info 'organization). This script leaves that installation alone and does not add a second copy.'
        Info 'Update it with the complete newer MSI. Replacing individual files can break Secure Screens.'
        Info 'Uninstalling removes Secure Screens access. Ask your IT department if you need help.'
    }

    # Where an existing per-user Glide lives: a running one, a firewall rule, a shortcut, a
    # sign-in entry, or the default. The MSI's folder doesn't count (that copy is the MSI's to
    # update or remove), nor do Downloads, temp folders or a cargo build folder (target\release,
    # target\debug): the viewer shouldn't live there (docs/INSTALL.md).
    function Find-InstallDir([string]$MsiDir) {
        $candidates = @()
        foreach ($proc in @(Get-Process -Name $ProcessNames -ErrorAction SilentlyContinue)) {
            try { if ($proc.Path) { $candidates += $proc.Path } } catch { }
        }
        $candidates += @(Get-GlideRules | ForEach-Object { $_.Program } | Select-Object -Unique)
        $links = @($StartMenu, $Startup) + @($OldShortcutNames | ForEach-Object { Join-Path $StartMenuDir $_ })
        foreach ($s in $links) {
            $info = Get-ShortcutInfo $s
            if ($info -and $info.Target) { $candidates += $info.Target }
        }
        foreach ($name in @($RunValue, $OldRunValue)) {
            $runExe = Get-RunExe $name
            if ($runExe) { $candidates += $runExe }
        }
        $avoid = @((Join-Path $env:USERPROFILE 'Downloads'), [IO.Path]::GetTempPath())
        foreach ($c in $candidates) {
            if (-not $c) { continue }
            try { if (-not (Test-Path -LiteralPath $c -PathType Leaf)) { continue } } catch { continue }
            $folder = [IO.Path]::GetDirectoryName($c)
            # Glide is updating itself: the program that does it is in a folder of the installed one.
            if ($folder -match '^(.+)\\\.update(\\[^\\]+)?$') {
                $folder = $Matches[1]
                if (-not (Test-Path -LiteralPath (Join-Path $folder $ExeName) -PathType Leaf)) { continue }
            }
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
        @(Get-Process -Name $ProcessNames -ErrorAction SilentlyContinue | Where-Object {
            $path = $null
            try { $path = $_.Path } catch { }
            $_.SessionId -eq $session -and $path -and (Test-SamePath ([IO.Path]::GetDirectoryName($path)) $Folder)
        })
    }

    # Drain both pipes while waiting. A stalled program or inherited pipe must not
    # hang the installer before it can report a failure or roll back.
    function Invoke-GlideProbe([string]$Exe, [string]$Argument) {
        $p = $null
        try {
            $psi = New-Object Diagnostics.ProcessStartInfo
            $psi.FileName = $Exe
            $psi.WorkingDirectory = [IO.Path]::GetDirectoryName($Exe)
            $psi.Arguments = $Argument
            $psi.UseShellExecute = $false
            $psi.CreateNoWindow = $true
            $psi.RedirectStandardOutput = $true
            $psi.RedirectStandardError = $true
            $psi.EnvironmentVariables['GLIDE_NO_PARENT_CONSOLE'] = '1'
            $p = [Diagnostics.Process]::Start($psi)
            $outTask = $p.StandardOutput.ReadToEndAsync()
            $null = $p.StandardError.ReadToEndAsync()
            if (-not $p.WaitForExit(6000)) {
                try { $p.Kill() } catch { }
                throw "$Exe $Argument timed out"
            }
            if ($p.ExitCode -ne 0) { throw "$Exe $Argument failed (exit $($p.ExitCode))" }
            if (-not $outTask.Wait(1000)) { throw "timed out reading $Exe $Argument" }
            return ($outTask.Result -split "`r?`n" | Where-Object { $_.Trim() } | Select-Object -First 1)
        } finally {
            if ($p) { $p.Dispose() }
        }
    }

    # Asks the running Glide app for live sessions via `Glide.exe --sessions` (over its per-user
    # named pipe, catching Glide Cloud relayed sessions too). Returns @{ Host; Viewers } when
    # Glide 0.8.8+ answered, else $null (caller falls back to the TCP/process heuristic).
    function Query-LiveSessions([string]$Folder) {
        $exe = Join-Path $Folder 'Glide.exe'
        if (-not (Test-Path -LiteralPath $exe -PathType Leaf)) { return $null }
        try {
            $line = Invoke-GlideProbe $exe '--sessions'
            if ($line -and $line.Trim() -match '^sessions host=(none|direct|cloud) viewers=(\d+)$') {
                return @{ Host = $Matches[1]; Viewers = [int]$Matches[2] }
            }
        } catch { }
        return $null
    }

    # The sessions $Procs run, one line each: asks the running Glide app first (`--sessions`, which
    # sees direct and Glide Cloud relayed host sessions), falling back to TCP port + `--session`
    # process inspection for older releases (or when only a standalone process runs).
    function Get-LiveSessions([object[]]$Procs, [string]$Folder) {
        $ids = @($Procs | ForEach-Object { [int]$_.Id })
        if ($ids.Count -eq 0) { return }
        $hostPortNow = Get-HostPort
        $conns = @()
        try {
            $conns = @(Get-NetTCPConnection -State Established -ErrorAction Stop | Where-Object { $ids -contains [int]$_.OwningProcess })
        } catch { }
        $sessionIds = @()
        try {
            # 0.7's "Glide Viewer.exe" was a session window whatever its arguments.
            $sessionIds = @(Get-CimInstance Win32_Process -Filter "Name = 'Glide.exe' OR Name = 'Glide Viewer.exe'" -ErrorAction Stop | Where-Object {
                $ids -contains [int]$_.ProcessId -and ([string]$_.Name -eq 'Glide Viewer.exe' -or [string]$_.CommandLine -match '(^|\s)--session(\s|$)')
            } | ForEach-Object { [int]$_.ProcessId })
        } catch { }
        $queried = Query-LiveSessions $Folder
        if ($null -ne $queried -and $queried.Host -eq 'cloud') {
            'a Glide Cloud session is controlling this PC'
        } else {
            $direct = @($conns | Where-Object { [int]$_.LocalPort -eq $hostPortNow -and $sessionIds -notcontains [int]$_.OwningProcess } | ForEach-Object {
                "a Mac at $($_.RemoteAddress) is controlling this PC"
            })
            if ($direct.Count -gt 0) {
                $direct
            } elseif ($null -ne $queried -and $queried.Host -eq 'direct') {
                'another computer is controlling this PC'
            }
        }
        foreach ($sessionId in $sessionIds) {
            $remote = @($conns | Where-Object { [int]$_.OwningProcess -eq $sessionId } | ForEach-Object { [string]$_.RemoteAddress } | Select-Object -Unique)
            if ($remote.Count -gt 0) { "this PC is controlling the computer at $($remote -join ', ')" }
            # A window still trying to reach a computer (say, a Mac that's asleep) only stops a run
            # someone can answer; unattended updates go ahead.
            elseif ($Interactive) { 'a Glide window is connecting to a computer' }
        }
        if ($sessionIds.Count -eq 0 -and $null -ne $queried -and $queried.Viewers -gt 0 -and $Interactive) {
            'a Glide window is connecting to a computer'
        }
    }

    # -CheckSessions (update or uninstall): a live session is reported first, and needs a yes (or -Yes -Force).
    function Stop-Viewer([string]$Folder, [switch]$CheckSessions, [string]$Action = 'update') {
        $verb = if ($Action -eq 'uninstall') { 'Uninstalling' } else { 'Upgrading' }
        $gerund = if ($Action -eq 'uninstall') { 'uninstalling' } else { 'updating' }
        # Glide.exe (the app, its windows, the host agent) and the 0.7 programs.
        $procs = @(Get-GlideProcesses $Folder)
        # Started again after the update, so a Mac can still reach this PC.
        $state.GlideWasRunning = $procs.Count -gt 0
        if ($procs.Count -eq 0) { return $true }
        $live = @()
        if ($CheckSessions) { $live = @(Get-LiveSessions $procs $Folder | Select-Object -Unique) }
        if ($live.Count -gt 0) {
            Warn 'Glide is in use:'
            foreach ($line in $live) { Info "  $line" }
            if ($Interactive) {
                if (-not (Confirm "$verb now disconnects this session. Continue?" $false)) {
                    throw "not $gerund while a session is live. Run this again when it is over."
                }
            } elseif ($Force) {
                Warn "-Force: $gerund anyway; the session above ends now."
            } else {
                throw "not $gerund unattended while a session is live. Run this again when it is over, or add -Force to end it."
            }
        } else {
            Info 'Glide is running from this folder. It has to close to be replaced (its windows close too).'
            if (-not (Confirm 'Close it now?' $true)) { return $false }
        }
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

    # Glide may be in the middle of updating itself in $Folder (docs/design/UPDATES.md): a helper works in
    # its folder .update, and goes on at the next sign-in if it is stopped. What this script does counts
    # from now on, so nothing may put other files back later. After Stop-Viewer.
    function Stop-OwnUpdate([string]$Folder) {
        $run = Join-Path $Folder '.update\run'
        for ($i = 0; $i -lt 5; $i++) {
            $work = @(Get-GlideProcesses $run)
            if ($work.Count -eq 0) { break }
            # It had closed Glide, or was about to start it.
            $state.GlideWasRunning = $true
            foreach ($proc in $work + @(Get-GlideProcesses $Folder)) {
                try { $proc.Kill() } catch { }
                try { [void]$proc.WaitForExit(10000) } catch { }
            }
        }
        if (@(Get-GlideProcesses $run).Count -gt 0) { throw 'Glide is still updating. Wait for the update to finish and run this again.' }
        if (@(Get-GlideProcesses $Folder).Count -gt 0) { throw 'Glide is still running; quit it (notification area) and run this again' }
    }

    # Preserve the pending update and its RunOnce entry until the replacement works.
    function Remove-OwnUpdate([string]$Folder) {
        $helper = Join-Path $Folder ".update\run\$ExeName"
        # In quotes: [string]() of a pipeline that gives nothing is $null, and there is usually no such value.
        $command = "$(Get-ItemProperty -Path $RunOnceKey -Name $RunOnceValue -ErrorAction SilentlyContinue | ForEach-Object { $_.$RunOnceValue })"
        if ($command.IndexOf($helper, [StringComparison]::OrdinalIgnoreCase) -ge 0) { Remove-ItemProperty -Path $RunOnceKey -Name $RunOnceValue }
        $work = Join-Path $Folder '.update'
        if (-not (Test-Path -LiteralPath $work)) { return }
        try {
            # Not Remove-Item: Windows PowerShell's follows a link out of the folder.
            $link = [bool]([IO.File]::GetAttributes($work) -band [IO.FileAttributes]::ReparsePoint)
            [IO.Directory]::Delete($work, -not $link)
        } catch { Warn "couldn't remove ${work}: $($_.Exception.Message)" }
    }

    # Start Glide in the background, as the sign-in entry does: it takes over a 0.7 setup, and
    # starts the host agent if this computer can be controlled. Not from an elevated installer: the
    # host agent refuses to run as administrator.
    function Start-Background([string]$Exe) {
        $principal = New-Object Security.Principal.WindowsPrincipal([Security.Principal.WindowsIdentity]::GetCurrent())
        if ($principal.IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)) {
            Warn 'This PowerShell runs as administrator, so Glide is not started from here. Open Glide from the Start menu.'
            return $false
        }
        try {
            Start-Exe $Exe '--background'
            return $true
        } catch {
            Warn "Glide could not be started: $($_.Exception.Message)"
            return $false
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
    # $Obsolete: programs whose local rules all go (the 0.7 exes in the install folder).
    function Set-FirewallRules([object[]]$Items, [string[]]$Obsolete = @()) {
        $rules = Get-GlideRules
        $old = @($rules | Where-Object { $r = $_; $_.Local -and @($Obsolete | Where-Object { Test-SamePath $r.Program $_ }).Count -gt 0 })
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
        $seen = @{}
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
            # Rules for a copy in another folder (once per program: two items may share one).
            if (-not $seen.ContainsKey($name)) {
                $seen[$name] = $true
                $stale += @($rules | Where-Object {
                    $_.Local -and ([IO.Path]::GetFileName($_.Program) -eq $name) -and -not (Test-SamePath $_.Program $item.Exe)
                }).Count
            }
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
        $stale += $old.Count
        if ($todo.Count -eq 0 -and $todoTs.Count -eq 0 -and $stale -eq 0) { return }
        if (-not $Interactive) {
            # Unattended, nothing is changed, but a missing rule is said plainly (an update from 0.7
            # leaves the old "Glide Host" rule naming glide-host.exe, and Glide.exe then has none
            # for its port). Windows Security may still prompt the moment Glide.exe starts
            # listening, even from the host agent, which has no window: Allow there needs
            # administrator rights, and while the prompt is unanswered (or once it is cancelled)
            # Windows adds Block rules for Glide.exe, which keep the Mac out until This computer ->
            # Repair removes them.
            foreach ($item in $todo) {
                Warn "Windows Firewall has no rule letting the Mac reach $($item.Label) on TCP $($item.Port): the Mac can't connect to this PC there (-Yes adds no rules)."
            }
            if ($todo.Count -gt 0) {
                Warn 'When Glide starts listening, a Windows Security prompt may ask whether to allow it. Choosing Allow'
                Warn 'needs administrator rights; without them, or if the prompt is cancelled, Windows blocks Glide.'
                Warn 'To fix it, open Glide -> This computer -> Repair (Windows asks for administrator approval), or run in an administrator PowerShell:'
                foreach ($item in $todo) {
                    Warn "  New-NetFirewallRule -DisplayName $(Quote $item.Rule) -Direction Inbound -Program $(Quote $item.Exe) -Protocol TCP -LocalPort $($item.Port) -Action Allow -Profile Private,Domain"
                }
                Warn 'Or run this script again without -Yes.'
            } elseif ($stale -gt 0) {
                Info 'Old firewall rules for Glide stay (-Yes). This computer -> Repair in Glide removes them.'
            }
            if ($todoTs.Count -gt 0) {
                Info "For Tailscale: run this script without -Yes to add a rule for the Tailscale adapter only, or set"
                Info "that network to Private (Set-NetConnectionProfile -InterfaceAlias $(Quote $tsAlias) -NetworkCategory Private, as administrator)."
            }
            return
        }
        $missing = $todo.Count -gt 0 -or $todoTs.Count -gt 0
        if ($missing) {
            Info 'Windows Firewall has to let the Mac in. Changing it needs administrator rights (Windows asks).'
        } else {
            Info 'Old firewall rules for Glide are left over. Removing them needs administrator rights (Windows asks).'
        }
        # Only what is missing: a rule that already admits the Mac (perhaps narrowed to its IP by
        # the user) is left as it is.
        $what = @($todo | ForEach-Object { "$($_.Label) (TCP $($_.Port))" }) -join ' and '
        $parts = @()
        if ($todo.Count -gt 0) { $parts += "Allow $what on Private and Domain networks" }
        if ($todoTs.Count -gt 0) {
            $whatTs = @($todoTs | ForEach-Object { "$($_.Label) (TCP $($_.Port))" }) -join ' and '
            $parts += "allow $whatTs on the Tailscale adapter from tailnet addresses ($($TailnetRanges -join ', '))"
        }
        if ($stale -gt 0) { $parts += "remove $stale old rule(s) for Glide (other folders, or the 0.7 programs)" }
        $question = $parts -join ', and '
        if ($todo.Count -eq 0) { $question = $question.Substring(0, 1).ToUpper() + $question.Substring(1) }
        if ($todoTs.Count -gt 0) { Info "The Tailscale rule applies only on the $tsAlias adapter (Public profile) and only to tailnet addresses." }
        if (-not (Confirm "${question}?" $true)) {
            if ($todo.Count -gt 0) {
                Info 'No firewall rules. Windows asks on the first connection from the Mac instead.'
            } elseif ($missing) {
                Info 'No rule for the Tailscale adapter.'
            } else {
                Info 'The old rules stay. This computer -> Repair in Glide removes them.'
            }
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
        foreach ($o in $Obsolete) {
            $cmd += "`$o = $(Quote $o); foreach (`$f in @(Get-NetFirewallApplicationFilter -PolicyStore PersistentStore -ErrorAction SilentlyContinue | " +
                "Where-Object { [string]::Equals([Environment]::ExpandEnvironmentVariables(`$_.Program), `$o, [StringComparison]::OrdinalIgnoreCase) })) { " +
                "`$f | Get-NetFirewallRule -ErrorAction SilentlyContinue | Remove-NetFirewallRule -ErrorAction Continue }; "
        }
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

    # Keep two installers from interleaving a replacement and its rollback. Windows
    # closes and removes the lock file even if PowerShell is interrupted.
    function Lock-InstallFolder([string]$Folder) {
        try {
            [void][IO.Directory]::CreateDirectory($Folder)
            return [IO.FileStream]::new((Join-Path $Folder '.glide-install.lock'), [IO.FileMode]::CreateNew,
                [IO.FileAccess]::Write, [IO.FileShare]::None, 4096, [IO.FileOptions]::DeleteOnClose)
        } catch {
            throw "cannot lock $Folder. Check that the folder is writable and another Glide installer isn't running. $($_.Exception.Message)"
        }
    }

    # tools/release.sh viewer-zip writes a flat archive. Extract only to names we
    # supply, never paths from the zip. Releases before the notices file still work.
    function Expand-GlideRelease([string]$Archive, [string]$Stage, [string]$ExpectedVersion) {
        Add-Type -AssemblyName System.IO.Compression.FileSystem
        $programs = @($ExeName) + $LegacyExeNames
        $allowed = $programs + @('README.txt', 'LICENSE.txt', 'THIRD_PARTY_NOTICES.txt')
        $entries = @{}
        $package = [IO.Compression.ZipFile]::OpenRead($Archive)
        try {
            foreach ($entry in $package.Entries) {
                $name = $entry.FullName
                if ($name -notin $allowed) { throw "unexpected file '$name' in the Glide zip" }
                if ($entries.ContainsKey($name)) { throw "duplicate file '$name' in the Glide zip" }
                if ($entry.Length -lt 1 -or $entry.Length -gt 200MB) { throw "invalid size for $name in the Glide zip" }
                $entries[$name] = $entry
            }
            foreach ($name in $allowed) {
                if (-not $entries.ContainsKey($name)) {
                    if ($name -in $programs) { throw "missing $name. Use the Windows x64 release zip from Glide 0.8 or later." }
                    continue
                }
                $path = Join-Path $Stage $name
                [IO.Compression.ZipFileExtensions]::ExtractToFile($entries[$name], $path)
                if ((Get-Item -LiteralPath $path).Length -ne $entries[$name].Length) { throw "incomplete file $name" }
                if ($name -in $programs) {
                    $v = Get-ExeVersion $path
                    if (-not $v -or $v -notmatch '^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$') { throw "$name has no valid Glide version" }
                    if (-not $ExpectedVersion) { $ExpectedVersion = $v }
                    if ($v -cne $ExpectedVersion) { throw "$name is version $v, expected $ExpectedVersion" }
                }
            }
        } finally { $package.Dispose() }
        $names = @($allowed | Where-Object { $_ -ne $ExeName -and $entries.ContainsKey($_) }) + $ExeName
        return @{ Version = $ExpectedVersion; Names = $names }
    }

    # Stage on the destination volume so each replacement can save the original
    # and publish the new file in one operation. Replace Glide.exe last.
    function Install-GlideFiles([string]$Archive, [string]$Target, [string]$ExpectedVersion) {
        $stage = Join-Path $Target ('.install-' + [Guid]::NewGuid().ToString('N'))
        $backup = Join-Path $stage 'old'
        $keepBackup = $false
        try {
            [void][IO.Directory]::CreateDirectory($backup)
            try { $release = Expand-GlideRelease $Archive $stage $ExpectedVersion }
            catch { throw "cannot prepare $Archive in $Target. $($_.Exception.Message)" }
            $version = $release.Version
            foreach ($name in $release.Names) {
                $dest = Join-Path $Target $name
                if ((Test-Path -LiteralPath $dest) -and ([IO.File]::GetAttributes($dest) -band
                        ([IO.FileAttributes]::Directory -bor [IO.FileAttributes]::ReparsePoint -bor [IO.FileAttributes]::ReadOnly))) {
                    throw "cannot replace $dest. Choose a writable installation folder without links or read-only files."
                }
            }
            if (-not (Stop-Viewer $Target -CheckSessions)) { throw 'Glide is still running. Quit it in the notification area and run this again.' }
            Stop-OwnUpdate $Target
            $changed = @()
            $added = @()
            $keepBackup = $true
            try {
                foreach ($name in $release.Names) {
                    $src = Join-Path $stage $name
                    $dest = Join-Path $Target $name
                    if ([IO.File]::Exists($dest)) {
                        [IO.File]::Replace($src, $dest, (Join-Path $backup $name))
                    } else {
                        [IO.File]::Move($src, $dest)
                        $added += $name
                    }
                    $changed = @($name) + $changed
                    # Replace can preserve the old file's Zone.Identifier stream.
                    Unblock-File -LiteralPath $dest
                }
                $banner = Invoke-GlideProbe (Join-Path $Target $ExeName) '--version'
                if (-not $banner -or $banner -cnotmatch ('^Glide ' + [regex]::Escape($version) + '(?: |,)')) {
                    throw "Glide.exe did not report version $version"
                }
                Remove-OwnUpdate $Target
            } catch {
                $failure = "could not install $dest. $($_.Exception.Message)"
                $errors = @()
                # ReplaceFile can fail after moving the original to the backup.
                if ($name -notin $changed -and [IO.File]::Exists((Join-Path $backup $name))) {
                    $changed = @($name) + $changed
                }
                foreach ($name in $changed) {
                    try {
                        $dest = Join-Path $Target $name
                        $old = Join-Path $backup $name
                        if ($name -in $added) {
                            [IO.File]::Delete($dest)
                        } elseif ([IO.File]::Exists($dest)) {
                            [IO.File]::Replace($old, $dest, [NullString]::Value)
                        } else {
                            [IO.File]::Move($old, $dest)
                        }
                    } catch { $errors += "$name ($($_.Exception.Message))" }
                }
                if ($errors) { throw "$failure Could not restore $($errors -join ', '). Recovery files are in $stage." }
                $keepBackup = $false
                $exe = Join-Path $Target $ExeName
                if ($state.GlideWasRunning -and -not $NoLaunch -and [IO.File]::Exists($exe)) { [void](Start-Background $exe) }
                throw "$failure Rolled back the file changes. Close Glide and any programs using its files, then retry."
            }
            $keepBackup = $false
            return $version
        } finally {
            if (-not $keepBackup -and [IO.Directory]::Exists($stage)) {
                try { [IO.Directory]::Delete($stage, $true) } catch { Warn "could not clean up ${stage}: $($_.Exception.Message)" }
            }
        }
    }

    function Install-Viewer {
        Write-Host 'Glide setup' -NoNewline; Write-Host " ($Repo)" -ForegroundColor DarkGray

        $msiDir = Get-MsiInstallDir
        if ($msiDir) {
            Step 'Glide is already installed for all users'
            Show-MsiInstall $msiDir
            return
        }

        if (-not [Environment]::Is64BitOperatingSystem) { throw 'Glide needs 64-bit Windows 10 or 11.' }
        if ($env:PROCESSOR_ARCHITECTURE -eq 'ARM64' -or $env:PROCESSOR_ARCHITEW6432 -eq 'ARM64') {
            Warn 'This PC has an ARM processor: x64 Glide runs under emulation and is untested there.'
        }
        # TLS 1.2 for GitHub, for this run only: the caller's session gets its setting back.
        $savedProtocol = [Net.ServicePointManager]::SecurityProtocol
        $tmp = Join-Path ([IO.Path]::GetTempPath()) ("glide-" + [Guid]::NewGuid().ToString('N'))
        try {
            [Net.ServicePointManager]::SecurityProtocol = $savedProtocol -bor [Net.SecurityProtocolType]::Tls12
            [void][IO.Directory]::CreateDirectory($tmp)
            # 1. Get the zip.
            $ver = $null
            if ($Zip) {
                $zipPath = Resolve-InstallPath $Zip
                Step "Using $zipPath"
                if (-not (Test-Path -LiteralPath $zipPath -PathType Leaf)) { throw "$zipPath not found" }
                $source = $zipPath
            } else {
                Step 'Downloading Glide'
                $ver = $Version
                if (-not $ver) {
                    $release = Get-Download "https://api.github.com/repos/$Repo/releases/latest"
                    $ver = $release.tag_name
                }
                if (-not $ver -or $ver -cnotmatch '^v?([0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?)\z') {
                    throw "invalid Glide release '$ver'. Expected a version such as 1.0.0 or 1.0.0-rc.1."
                }
                $ver = $Matches[1]
                # Glide-<ver>-windows-x64.zip from 0.8 on (Glide.exe); 0.7's was Glide-Viewer-<ver>-…,
                # which this script can't install (use install.ps1 from that release's tag).
                $name = "Glide-$ver-windows-x64.zip"
                $base = "https://github.com/$Repo/releases/download/v$ver"
                Get-Download "$base/SHA256SUMS" (Join-Path $tmp 'SHA256SUMS')
                $want = Get-ReleaseHash (Join-Path $tmp 'SHA256SUMS') $name
                Info "release v${ver}: $name"
                $zipPath = Join-Path $tmp $name
                Get-Download "$base/$name" $zipPath
                $got = (Get-FileHash -LiteralPath $zipPath -Algorithm SHA256).Hash
                if ($got -ne $want.ToUpperInvariant()) { throw "checksum mismatch for $name (expected $want, got $got). Not installing." }
                Ok 'checksum matches SHA256SUMS'
                $source = "release v$ver"
            }

            # 2. Where to put it.
            Step 'Installing'
            if ($Dir) {
                $target = Resolve-InstallPath $Dir
            } else {
                $target = Find-InstallDir $msiDir
                Info 'Keep Glide in one folder: Windows Firewall rules are tied to the path of the exe.'
                while ($true) {
                    $answer = Ask 'Install folder:' $target
                    try { $target = Resolve-InstallPath $answer; break } catch {
                        if (-not $Interactive) { throw }
                        Warn "'$answer' is not a folder path: $($_.Exception.Message)"
                    }
                }
            }
            $exe = Join-Path $target $ExeName
            $legacyExes = @($LegacyExeNames | ForEach-Object { Join-Path $target $_ })
            $state.InstallLock = Lock-InstallFolder $target
            $old = Get-ExeVersion $exe
            if (-not $old) { $old = Get-ExeVersion $legacyExes[0] }
            if ($old -and -not $Zip -and -not $Version) {
                # The latest public release can lag a preview or a managed rollout.
                $installed = $old.Split('-')[0] -as [version]
                if ($installed -and $installed -gt [version]$ver.Split('-')[0]) {
                    throw "Glide $old is newer than the latest release ($ver). To install that older release explicitly, use -Version $ver."
                }
            }
            # Detect unreadable settings before closing Glide. Read them again after
            # it closes in case it saved changes in the meantime.
            $null = Read-ViewerConfig
            $new = Install-GlideFiles $zipPath $target $ver
            if ($old) { Ok "updated $old -> $new" } else { Ok "installed $new ($source)" }
            Info $exe

            # 3. The connection, saved in Glide's settings ("host" and "accept_incoming": Glide
            # turns them into the current saved computer when it starts).
            $config = Read-ViewerConfig
            # Older versions of this script put the Mac's address (or --listen) on the shortcut.
            $legacy = ''
            $existing = Get-ShortcutInfo $StartMenu
            if ($existing -and $existing.Arguments -and $existing.Arguments.Trim() -notmatch '^-') { $legacy = ($existing.Arguments.Trim() -split '\s+')[0] }
            $savedHost = [string](Get-ConfigValue $config 'host')
            $currentHost = if ($savedHost.Trim()) { $savedHost.Trim() } else { $legacy }
            $savedAccept = Get-ConfigValue $config 'accept_incoming'
            # Reverse connect: an existing setup keeps its choice; a new computer starts without.
            $currentAccept = if ($currentHost -and $savedAccept -is [bool]) { $savedAccept } else { $false }
            $listenPort = $Port
            $savedPort = (Get-ConfigValue $config 'listen_port') -as [int]
            if ($savedPort -gt 0 -and $savedPort -le 65535) { $listenPort = $savedPort }

            $lanOff = Test-LanModeDisabled
            $macAddress = $currentHost
            $accept = $currentAccept
            # Reverse connect chosen here (-Reverse, or a yes to the question), not kept from before.
            $acceptChosen = [bool]$Reverse
            if ($Mac) {
                $macAddress = $Mac.Trim()
                $accept = [bool]$Reverse -or ((Test-SamePath $macAddress $currentHost) -and $currentAccept -and -not $NoListen)
            } elseif ($Reverse) {
                if (-not $currentHost) { throw "-Reverse needs the Mac's address (-Mac)" }
                $accept = $true
            } elseif ($Listen) {
                $macAddress = ''
            } elseif ($NoListen) {
                if (-not $currentHost) { throw "-NoListen needs the Mac's address (-Mac)" }
                $accept = $false
            } elseif ($Interactive) {
                Step 'Connecting to the Mac'
                Info "Glide dials the Mac at its address. If this PC can't reach the Mac (a firewall on the way),"
                Info 'the Mac can connect to this PC instead (reverse connect). Most networks need only the first.'
                $question = if ($currentHost) { "The Mac's address (name or IP, optionally :port; - for none):" } else { "The Mac's address (optional; name or IP, optionally :port):" }
                while ($true) {
                    $answer = Ask $question $currentHost
                    $macAddress = if ($answer -eq '-') { '' } else { $answer }
                    if ($macAddress -notmatch '[\s/\\]') { break }
                    Warn "'$macAddress' is not an address: use the Mac's IP address or name, for example 192.168.1.50"
                }
                if ($macAddress -and -not $lanOff) {
                    $accept = Confirm 'Also let the Mac connect to this PC (reverse connect; needs a Windows Firewall rule)?' $currentAccept
                    $acceptChosen = $true
                }
            }
            if ($macAddress -match '[\s/\\]') { throw "'$macAddress' is not an address: use the Mac's IP address or name, for example 192.168.1.50" }
            if (-not $macAddress) { $accept = $true }   # without the address Glide can only wait for the Mac
            if ($lanOff) {
                # The viewer refuses LAN connections then: it doesn't listen, and no firewall rules.
                $accept = $false
                Warn 'Your organization turned LAN connections off (DisableLANMode policy): Glide does not'
                Warn 'listen for the Mac, and no Windows Firewall rules are added. Connections go through Glide Cloud.'
            }

            Set-ConfigValue $config 'host' $(if ($macAddress) { $macAddress } else { $null })
            Set-ConfigValue $config 'accept_incoming' ([bool]$accept)
            if ($accept -and $acceptChosen -and -not (Get-ConfigValue $config 'reverse_connect_reviewed')) {
                # Glide turns reverse connect off once in a config from 0.7 or 0.8.0, whose "on" was
                # 0.7's default (windows/src/reverse.rs, review). Do that review here, so it keeps the
                # choice just made: off for the other saved computers with an address; Glide turns
                # it on for this Mac from "host" and "accept_incoming" when it starts.
                foreach ($c in @(Get-ConfigValue $config 'connections')) {
                    if ($c -and $c.PSObject.Properties['address'] -and ([string]$c.address).Trim()) { Set-ConfigValue $c 'accept_incoming' $false }
                }
                Set-ConfigValue $config 'reverse_connect_reviewed' $true
            }
            if (Save-ViewerConfig $config) { Ok "saved in $ConfigFile" } else { Ok "$ConfigFile unchanged" }

            if ($macAddress) {
                Ok "Glide dials the Mac at $macAddress"
                $hp = Split-HostPort $macAddress
                if (Test-Port $hp[0] $hp[1]) {
                    Ok "the Mac answers on port $($hp[1])"
                } elseif ($accept) {
                    Info "Nothing answers at $($hp[0]) on port $($hp[1]) yet. Glide keeps trying, and the Mac can connect to this PC."
                } else {
                    Warn "nothing answers at $($hp[0]) on port $($hp[1]) yet. Is Glide Host running on the Mac (menu bar icon)?"
                    Warn 'Glide keeps retrying, so it connects once the host is reachable.'
                }
            }
            if ($accept) {
                if ($macAddress) { Ok "reverse connect: Glide also listens on port $listenPort, so the Mac can connect to this PC" }
                else { Ok "Glide waits for the Mac to connect on port $listenPort" }
                $ip = Get-LocalAddress
                Info ("If only the Mac can reach this PC, enter this PC's address in Glide Host's setup window on the Mac" + $(if ($ip) { ": $ip" } else { '.' }))
            } elseif (-not $lanOff) {
                Ok 'Glide only dials the Mac (reverse connect off)'
            }
            # Firewall rules for Glide.exe: TCP 7421 (a Mac controls this PC, when This computer ->
            # "Allow this computer to be controlled" is on), and the viewer's port while reverse
            # connect is on. The 0.7 programs' rules in this folder go. None when the policy turns
            # LAN connections off.
            if (-not $lanOff) {
                $fwItems = @([pscustomobject]@{ Exe = $exe; Rule = $FirewallRule; Port = (Get-HostPort); Label = 'Glide (your Mac controls this PC)' })
                if ($accept) { $fwItems += [pscustomobject]@{ Exe = $exe; Rule = $ReverseFirewallRule; Port = $listenPort; Label = 'Glide (reverse connect)' } }
                Set-FirewallRules $fwItems $legacyExes
            }

            # 4. One Start menu shortcut (no arguments); 0.7's go when they start this folder's
            # programs.
            Set-Shortcut $StartMenu $exe
            Ok 'Start menu: Glide'
            foreach ($n in $OldShortcutNames) {
                $s = Join-Path $StartMenuDir $n
                $info = Get-ShortcutInfo $s
                if ($info -and $info.Target -and (Test-SamePath ([IO.Path]::GetDirectoryName($info.Target)) $target)) {
                    Remove-Item -LiteralPath $s -Force
                    Ok "removed the old Start menu entry $([IO.Path]::GetFileNameWithoutExtension($n))"
                }
            }
            # "Open Glide when I sign in": unattended (-Yes) it stays as it is.
            $config = Read-ViewerConfig
            $autostartNow = Get-Autostart $config
            if (Confirm 'Open Glide when you sign in to Windows? (Its window opens.)' $autostartNow) {
                Set-Autostart $true $exe
                Ok 'opens at sign-in, with its window'
            } elseif ($Interactive -or (Get-ConfigValue $config 'open_at_signin') -isnot [bool]) {
                Set-Autostart $false $exe
                Ok 'does not open at sign-in (while this computer can be controlled it still starts then, without a window)'
            }

            # 5. Start it. In the background first: the first start takes over a 0.7 setup (sign-in
            # entries, control of this PC) and starts the host agent if this PC can be controlled.
            if (-not $NoLaunch) {
                # With "Open Glide when I sign in" on, that start opens its window, too.
                $opens = Get-Autostart (Read-ViewerConfig)
                $started = Start-Background $exe
                if ($started -and $state.GlideWasRunning) { Ok 'started Glide again (it was running)' }
                if ($started -and $Interactive -and ($opens -or (Confirm 'Open Glide now?' $true))) {
                    Start-Sleep -Milliseconds 800
                    Start-Exe $exe
                    Ok 'opened Glide'
                    Info 'Double-click your Mac to connect. The first time, the PC and the Mac both show a 6-digit'
                    Info 'code: if they match, confirm on both. To let your Mac control this PC: This computer ->'
                    Info 'Allow this computer to be controlled, then Pair New Mac.'
                }
            }

            Write-Host ''
            Write-Host "Glide is set up." -ForegroundColor Green
            Info "Glide:    $exe"
            Info "Settings: $ConfigFile"
            Info 'Run this installer again to update or change the connection.'
        } finally {
            [Net.ServicePointManager]::SecurityProtocol = $savedProtocol
            Remove-Item -LiteralPath $tmp -Recurse -Force -ErrorAction SilentlyContinue
        }
    }

    function Uninstall-Viewer {
        Step 'Uninstalling Glide'
        # The per-user copy only: an MSI install (all users) is the MSI's to remove, and its folder
        # is never picked here, so a per-user copy next to it can still be removed.
        $msiDir = Get-MsiInstallDir
        $target = if ($Dir) { Resolve-InstallPath $Dir } else { Find-InstallDir $msiDir }
        if ($msiDir -and (Test-SamePath $target $msiDir)) {
            Show-MsiInstall $msiDir
            return
        }
        if ([IO.Directory]::Exists($target)) { $state.InstallLock = Lock-InstallFolder $target }
        if (-not (Stop-Viewer $target -CheckSessions -Action 'uninstall')) { throw 'Glide is still running' }
        Stop-OwnUpdate $target
        Remove-OwnUpdate $target
        $exe = Join-Path $target $ExeName
        $legacyExes = @($LegacyExeNames | ForEach-Object { Join-Path $target $_ })
        $programs = @($exe) + $legacyExes
        if (@($programs | Where-Object { Test-Path -LiteralPath $_ }).Count -gt 0) {
            foreach ($p in $programs) { [IO.File]::Delete($p) }
            # The zip's text files, but only if they are ours (the folder may hold other files).
            $readme = Join-Path $target 'README.txt'
            if ((Test-Path -LiteralPath $readme) -and ((Get-Content -LiteralPath $readme -TotalCount 1) -like 'Glide*')) {
                Remove-Item -LiteralPath $readme -Force
                foreach ($f in 'LICENSE.txt', 'THIRD_PARTY_NOTICES.txt') { Remove-Item -LiteralPath (Join-Path $target $f) -Force -ErrorAction SilentlyContinue }
            }
            $state.EmptyFolder = $target
            Ok "removed $exe"
        } else {
            Info "no Glide in $target"
        }
        $links = @($StartMenu, $Startup, (Join-Path ([Environment]::GetFolderPath('Startup')) 'Glide Host.lnk')) + @($OldShortcutNames | ForEach-Object { Join-Path $StartMenuDir $_ })
        foreach ($s in $links) {
            $info = Get-ShortcutInfo $s
            if ($info -and (-not $info.Target -or (Test-SamePath ([IO.Path]::GetDirectoryName($info.Target)) $target))) { Remove-Item -LiteralPath $s -Force; Ok "removed $s" }
        }
        foreach ($name in @($RunValue, $OldRunValue, 'Glide Host')) {
            $runExe = Get-RunExe $name
            if ($runExe -and (Test-SamePath ([IO.Path]::GetDirectoryName($runExe)) $target)) {
                Remove-ItemProperty -Path $RunKey -Name $name -ErrorAction SilentlyContinue
                Ok "removed the sign-in entry $name"
            }
        }
        $left = @(Get-GlideRules | Where-Object { $r = $_; $_.Local -and @($programs | Where-Object { Test-SamePath $r.Program $_ }).Count -gt 0 })
        foreach ($program in @($left | ForEach-Object { $_.Program } | Select-Object -Unique)) {
            $names = ($left | Where-Object { $_.Program -eq $program } | ForEach-Object { $_.DisplayName } | Select-Object -Unique) -join ', '
            Info "Firewall rules still name $program ($names). Remove them in an administrator PowerShell with:"
            Info "  Get-NetFirewallApplicationFilter -PolicyStore PersistentStore | Where-Object { `$_.Program -eq $(Quote $program) } | Get-NetFirewallRule | Remove-NetFirewallRule"
        }
        if ($Purge) {
            Remove-Item -LiteralPath $ConfigDir -Recurse -Force -ErrorAction SilentlyContinue
            Remove-ItemProperty 'HKCU:\Software\Glide' WithdrawnUpdateKeys -ErrorAction SilentlyContinue
            Ok "removed $ConfigDir (settings, this PC's keys, the pairings)"
            $logDir = Join-Path $env:LOCALAPPDATA 'Glide'
            Get-ChildItem -LiteralPath $logDir -File -Force -ErrorAction SilentlyContinue |
                Where-Object { $_.Name -match '^(app|viewer|host|update)\.log(\.1)?$' } |
                Remove-Item -Force -ErrorAction SilentlyContinue
            if ((Test-Path -LiteralPath $logDir) -and -not (Get-ChildItem -LiteralPath $logDir -Force)) { Remove-Item -LiteralPath $logDir -Force }
            Ok "removed the logs in $logDir"
            if ($msiDir) { Info 'The all-users installation uses the same settings folder; it starts unpaired now.' }
        } else {
            Info "kept $ConfigDir (-Purge removes it)"
        }
        if ($msiDir) {
            Info "Glide is also installed for all users in $msiDir; that copy stays (Settings -> Apps -> Glide)."
        }
    }

    try {
        if ($args.Count) { throw "unexpected argument '$($args[0])'. See the options at the top of install.ps1." }
        if ($Zip -and $Version) { throw '-Zip and -Version exclude each other' }
        if ($Purge -and -not $Uninstall) { throw '-Purge requires -Uninstall' }
        if ($Mac -and (-not $Mac.Trim() -or $Mac.Trim() -match '[\s/\\]')) { throw 'use a computer name or IP address for -Mac, for example 192.168.1.50' }
        if ($Mac -and $Listen) { throw '-Mac and -Listen exclude each other' }
        if ($Reverse -and ($Listen -or $NoListen)) { throw '-Reverse excludes -Listen and -NoListen' }
        if ($NoListen -and $Listen) { throw '-NoListen and -Listen exclude each other' }
        if ($Uninstall) { Uninstall-Viewer } else { Install-Viewer }
    } catch {
        Write-Host ''
        Write-Host "error: $($_.Exception.Message)" -ForegroundColor Red
        # Run as a file (.\install.ps1, powershell -File): exit code 1. A script block parsed from a
        # file knows that file; with `irm | iex` or [scriptblock]::Create it has none, and `exit`
        # would close the caller's window.
        if ({ }.File) { exit 1 }
    } finally {
        if ($state.InstallLock) { $state.InstallLock.Dispose() }
        if ($state.EmptyFolder) {
            # Remove only an empty folder. A log or an unrelated file can stay.
            try { [IO.Directory]::Delete($state.EmptyFolder, $false) } catch { }
        }
    }
} @args
