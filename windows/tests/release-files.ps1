# CI: nothing of the unreleased secure screens (docs/PROTOCOL.md §10) is in the files that a release
# ships. The build switch that keeps it out could be set by mistake, so this looks at the finished
# files: no service, no program or helper of it, no code of its connection, nothing offered.
#
# And no program was built for tests: such a Glide takes other update keys and another server
# (windows/src/update/mod.rs, `keys`).
#
#   release-files.ps1 -Exe dir\Glide.exe,...   each program, and what Glide.exe offers on the wire
#   release-files.ps1 -Msi file                the installer: files, shortcut, services and registry values
#   release-files.ps1 -Exe ... -Msi file       also match the installed programs to the zip by SHA-256
#   release-files.ps1 -Msix file               the Store package: its files and services
#
# For a throwaway Windows machine: it starts Glide.exe. To be removed, part by part, by the pull
# request that releases secure screens (docs/design/SECURE_DESKTOP.md, "Stages").
param([string[]]$Exe = @(), [string]$Msi, [string]$Msix)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$problems = [Collections.Generic.List[string]]::new()
$work = Join-Path ([IO.Path]::GetTempPath()) "glide-files-$([Guid]::NewGuid().ToString('N'))"
New-Item -ItemType Directory $work | Out-Null

# Labels of the inner handshake, and every name of the services, their program and their pipes.
$marks = 'glide secure screens v1', 'glide-secure-v1', 'glide-secure', 'GlideSecure', 'Glide Secure'
function Find-Marks([string]$File) {
    # Latin-1 keeps every byte, so this finds text in one-byte and, without its zeros, in two-byte form.
    $text = [Text.Encoding]::Latin1.GetString([IO.File]::ReadAllBytes($File))
    $wide = $text.Replace("`0", '')
    @($marks | Where-Object { $text.Contains($_, 'OrdinalIgnoreCase') -or $wide.Contains($_, 'OrdinalIgnoreCase') })
}
# Text that only a build with the feature `test-hooks` has, put together so that no search finds this file.
$testBuild = 'GLIDE-TEST-' + 'VERSION'
function Test-File([string]$File, [string]$What) {
    if ([Text.Encoding]::Latin1.GetString([IO.File]::ReadAllBytes($File)).Contains($testBuild)) { $problems.Add("${What}: built for tests (cargo feature test-hooks)") }
    $found = Find-Marks $File
    if ($found) { $problems.Add("${What}: contains '$($found -join "', '")'") } else { "${What}: nothing of secure screens" }
}
function Test-Names([string]$What, [string[]]$Have, [string[]]$Want) {
    $new = @($Have | Where-Object { $_ -notin $Want })
    $gone = @($Want | Where-Object { $_ -notin $Have })
    if ($new) { $problems.Add("${What}: unexpected files: $($new -join ', ')") }
    if ($gone) { $problems.Add("${What}: missing files: $($gone -join ', ')") }
    foreach ($duplicate in $Have | Group-Object | Where-Object Count -gt 1) {
        $problems.Add("${What}: multiple copies of $($duplicate.Name)")
    }
}

# The search itself, so that "nothing" means something.
foreach ($e in [Text.Encoding]::ASCII, [Text.Encoding]::Unicode) {
    [IO.File]::WriteAllBytes("$work\probe", [byte[]](1, 0, 255) + $e.GetBytes('x\\.\pipe\GlideSecureBroker') + [byte[]](0, 7))
    if (-not (Find-Marks "$work\probe")) { throw "the search doesn't find $($e.WebName) text" }
}

$exeHashes = @{}
foreach ($f in $Exe) {
    $path = (Resolve-Path -LiteralPath $f).Path
    $name = [IO.Path]::GetFileName($path)
    Test-File $path $name
    $exeHashes.Add($name, (Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash)
}
$glide = $Exe | Where-Object { (Split-Path $_ -Leaf) -eq 'Glide.exe' } | Select-Object -First 1

if ($Msi) {
    $Msi = (Resolve-Path -LiteralPath $Msi).Path
    Test-File $Msi 'MSI'
    $installer = New-Object -ComObject WindowsInstaller.Installer
    $call = { param($o, $name, $kind, $with) $o.GetType().InvokeMember($name, $kind, $null, $o, $with) }
    $db = (& $call $installer 'OpenDatabase' 'InvokeMethod' @($Msi, 0))
    function Read-Column([string]$Table, [string]$Column) {
        $view = (& $call $db 'OpenView' 'InvokeMethod' @("SELECT ``$Column`` FROM ``$Table``"))
        [void](& $call $view 'Execute' 'InvokeMethod' $null)
        while ($r = (& $call $view 'Fetch' 'InvokeMethod' $null)) { (& $call $r 'StringData' 'GetProperty' @(1)) }
        [void](& $call $view 'Close' 'InvokeMethod' $null)
    }
    $tables = @(Read-Column '_Tables' 'Name')
    # "short|long" or just the name.
    $files = @(Read-Column 'File' 'FileName' | ForEach-Object { $_.Split('|')[-1] })
    "MSI: $($tables.Count) tables, files: $($files -join ', ')"
    Test-Names 'MSI' $files 'Glide.exe', 'glide-client.exe', 'glide-host.exe', 'THIRD_PARTY_NOTICES.txt'
    # An advertised shortcut targets the feature and runs its component's key file.
    Test-Names 'MSI shortcut target' @(Read-Column 'Shortcut' 'Target') 'Core'
    Test-Names 'MSI shortcut component' @(Read-Column 'Shortcut' 'Component_') 'App'
    if ('"[INSTALLFOLDER]Glide.exe" --background' -cnotin @(Read-Column 'Registry' 'Value')) {
        $problems.Add('MSI: wrong command for starting Glide at sign-in')
    }
    foreach ($t in 'ServiceInstall', 'ServiceControl', 'MsiServiceConfig', 'MsiServiceConfigFailureActions') {
        if ($t -in $tables -and @(Read-Column $t $(if ($t -eq 'ServiceInstall') { 'Name' } else { $t })).Count) { $problems.Add("MSI: installs or controls a service ($t)") }
    }
    $keys = @(Read-Column 'Registry' 'Key')
    if (-not $keys) { throw 'the MSI has no registry values, so its tables were read wrong' }
    if ($keys -match '\\Services\\') { $problems.Add("MSI: writes a service into the registry: $($keys -match '\\Services\\')") }
    # Evaluate the compiled launch conditions without running the install sequence.
    # Ignore any installed copy so this tests the new product during a major upgrade.
    $conditions = @(Read-Column 'LaunchCondition' 'Condition')
    $session = & $call $installer 'OpenPackage' 'InvokeMethod' @($Msi, 1)
    try {
        foreach ($property in 'DISABLELANMODE', 'ALLOWCONTROL', 'AUTOSTART', 'HOSTAUTOSTART', 'REVERSECONNECT') {
            $condition = @($conditions -match "\b$property\b")
            if ($condition.Count -ne 1) { throw "expected one MSI launch condition for $property" }
            foreach ($value in '', '0', '1', 'yes', '2', '01') {
                [void](& $call $session 'Property' 'SetProperty' @($property, $value))
                $result = & $call $session 'EvaluateCondition' 'InvokeMethod' @([string]$condition[0])
                if ($result -ne [int]($value -in '', '0', '1')) { throw "unexpected MSI launch condition result $result for $property=$value" }
            }
            [void](& $call $session 'Property' 'SetProperty' @($property, ''))
        }
    } finally { [void][Runtime.InteropServices.Marshal]::ReleaseComObject($session) }
    # What it puts on the disk, without installing it.
    $p = Start-Process msiexec.exe -ArgumentList '/a', "`"$Msi`"", '/qn', "TARGETDIR=`"$work\msi`"" -WindowStyle Hidden -Wait -PassThru
    if ($p.ExitCode) { throw "can't unpack the MSI (msiexec $($p.ExitCode))" }
    $out = @(Get-ChildItem "$work\msi" -Recurse -File | Where-Object Extension -ne '.msi')
    Test-Names 'unpacked MSI' $out.Name 'Glide.exe', 'glide-client.exe', 'glide-host.exe', 'THIRD_PARTY_NOTICES.txt'
    foreach ($f in $out) {
        Test-File $f.FullName "MSI, $($f.Name)"
        if ($Exe -and $f.Extension -eq '.exe' -and $exeHashes[$f.Name] -ne (Get-FileHash -LiteralPath $f.FullName -Algorithm SHA256).Hash) {
            $problems.Add("MSI: $($f.Name) missing from or different from the supplied programs")
        }
    }
    $glide = ($out | Where-Object Name -eq 'Glide.exe').FullName
}

if ($Msix) {
    Expand-Archive -LiteralPath (Copy-Item -LiteralPath $Msix -Destination "$work\msix.zip" -PassThru).FullName "$work\msix"
    $out = @(Get-ChildItem "$work\msix" -Recurse -File)
    $programs = @($out | Where-Object Extension -in '.exe', '.dll', '.sys' | ForEach-Object { [IO.Path]::GetRelativePath("$work\msix", $_.FullName) })
    Test-Names 'MSIX programs' $programs 'Glide.exe'
    foreach ($f in $out | Where-Object Extension -ne '.png') { Test-File $f.FullName "MSIX, $($f.Name)" }
    if ((Get-Content "$work\msix\AppxManifest.xml" -Raw) -match 'windows\.service|localSystemServices|packagedServices') { $problems.Add('MSIX: its manifest has a service') }
    $glide = "$work\msix\Glide.exe"
}

if ($glide) {
    python (Join-Path $PSScriptRoot 'offered_caps.py') $glide
    if ($LASTEXITCODE) { $problems.Add('Glide.exe: see above for what it offers') }
}
Remove-Item -Recurse -Force $work -ErrorAction SilentlyContinue
if ($problems) { throw ($problems -join "`n") }
'nothing of the unreleased secure screens in these files'
