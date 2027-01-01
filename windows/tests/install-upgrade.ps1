# Exercise install.ps1 with a private directory and no registry, shortcut or process
# changes. With -ExeDir, also check the actual release resources and --version output.
param([string]$ExeDir)
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.IO.Compression.FileSystem
Add-Type -AssemblyName System.IO.Compression
$root = Split-Path (Split-Path $PSScriptRoot)
$errors = $null
$tree = [Management.Automation.Language.Parser]::ParseFile((Join-Path $root 'install.ps1'), [ref]$null, [ref]$errors)
if ($errors) { throw ($errors.Message -join ', ') }
foreach ($name in 'Lock-InstallFolder', 'Get-ReleaseHash', 'Expand-GlideRelease', 'Install-GlideFiles', 'Get-ExeVersion', 'Invoke-GlideProbe',
        'ConvertFrom-JsonText', 'Lock-ViewerConfig', 'Read-ViewerConfig', 'Save-ViewerConfig') {
    $fn = $tree.Find({ param($n) $n -is [Management.Automation.Language.FunctionDefinitionAst] -and $n.Name -eq $name }, $true)
    . ([scriptblock]::Create($fn.Extent.Text))
}
$ExeName = 'Glide.exe'
$LegacyExeNames = @('glide-client.exe', 'glide-host.exe')
$programs = @($ExeName) + $LegacyExeNames
$state = @{ Stops = 0; Cleanups = 0; GlideWasRunning = $false }
function Stop-Viewer($Folder, [switch]$CheckSessions) {
    if (-not $CheckSessions -or $Folder -ne $target) { throw 'missing session check' }
    $state.Stops++
    return $true
}
function Stop-OwnUpdate {
    if ($state.Updating) { throw 'Glide is still updating' }
}
function Remove-OwnUpdate { $state.Cleanups++ }
function Warn($Text) { throw $Text }
function Assert-Failure([scriptblock]$Action, [string]$Pattern) {
    try { & $Action } catch {
        if ($_.Exception.Message -notmatch $Pattern) { throw }
        return
    }
    throw "expected failure matching $Pattern"
}
function Write-TestZip([string[]]$Names) {
    [IO.File]::Delete($zip)
    $package = [IO.Compression.ZipFile]::Open($zip, [IO.Compression.ZipArchiveMode]::Create)
    try {
        foreach ($name in $Names) {
            if ($ExeDir -and $name -in $programs) {
                [void][IO.Compression.ZipFileExtensions]::CreateEntryFromFile($package, (Join-Path $ExeDir $name), $name)
            } else {
                $writer = [IO.StreamWriter]::new($package.CreateEntry($name).Open())
                try { $writer.Write("new $name") } finally { $writer.Dispose() }
            }
        }
    } finally { $package.Dispose() }
}
function Assert-Original {
    foreach ($name in $programs + 'personal.txt') {
        if ([IO.File]::ReadAllText((Join-Path $target $name)) -cne "old $name") { throw "$name changed" }
    }
    if ([IO.File]::Exists((Join-Path $target 'README.txt'))) { throw 'a new file survived rollback' }
    if (Get-ChildItem -LiteralPath $target -Force -Filter '.install-*') { throw 'staging files left behind' }
    if ($state.Cleanups) { throw 'removed the pending update on failure' }
}

$work = Join-Path ([IO.Path]::GetTempPath()) ("glide-test-" + [Guid]::NewGuid().ToString('N'))
$target = Join-Path $work 'Glide [test]'
$zip = Join-Path $work 'release.zip'
$lock = Lock-InstallFolder $target
try {
    Assert-Failure { Lock-InstallFolder $target } 'cannot lock'
    $manifest = Join-Path $work 'SHA256SUMS'
    $hash = 'ab' * 32
    [IO.File]::WriteAllText($manifest, "$hash *release.zip")
    if ((Get-ReleaseHash $manifest 'release.zip') -cne $hash) { throw 'checksum not found' }
    Assert-Failure { Get-ReleaseHash $manifest 'other.zip' } 'exactly one'
    [IO.File]::AppendAllText($manifest, "`n$hash  release.zip")
    Assert-Failure { Get-ReleaseHash $manifest 'release.zip' } 'exactly one'
    [IO.File]::WriteAllText($manifest, "oops  release.zip")
    Assert-Failure { Get-ReleaseHash $manifest 'release.zip' } 'exactly one'

    foreach ($name in $programs + 'personal.txt') { [IO.File]::WriteAllText((Join-Path $target $name), "old $name") }
    if ($ExeDir) {
        $ExeDir = (Resolve-Path -LiteralPath $ExeDir).ProviderPath
        $want = [IO.File]::ReadAllText((Join-Path $root 'VERSION')).Trim()
        Write-TestZip $programs
        if ((Install-GlideFiles $zip $target $want) -cne $want) { throw 'wrong build version' }
        foreach ($name in $programs) {
            $source = Get-FileHash -LiteralPath (Join-Path $ExeDir $name)
            $installed = Get-FileHash -LiteralPath (Join-Path $target $name)
            if ($source.Hash -ne $installed.Hash) { throw "$name differs from the built program" }
        }
    } else {
        # The synthetic files have no PE resources. The real reader must reject them.
        Write-TestZip $programs
        Assert-Failure { Install-GlideFiles $zip $target } 'no valid Glide version'
        function Get-ExeVersion($Exe) { return '1.2.3' }
        function Invoke-GlideProbe($Exe, $Argument) {
            if ($Argument -ne '--version' -or [IO.File]::ReadAllText($Exe) -ne 'new Glide.exe') { throw 'wrong version probe' }
            if ($state.BlockRestore) { $state.Held = [IO.File]::OpenRead($Exe) }
            return $banner
        }
        Write-TestZip @('Glide.exe', 'glide-client.exe')
        Assert-Failure { Install-GlideFiles $zip $target } 'missing glide-host.exe'
        Write-TestZip ($programs + 'GLIDE.EXE')
        Assert-Failure { Install-GlideFiles $zip $target } 'duplicate'
        Write-TestZip ($programs + '../personal.txt')
        Assert-Failure { Install-GlideFiles $zip $target } 'unexpected file'
        Write-TestZip ($programs + 'README.txt')
        Assert-Failure { Install-GlideFiles $zip $target '1.2.4' } 'expected 1.2.4'
        if ($state.Stops) { throw 'invalid archive stopped Glide' }
        Assert-Original

        # A helper that has not stopped still owns its update and the installed files.
        $state.Updating = $true
        try { Assert-Failure { Install-GlideFiles $zip $target } 'still updating' }
        finally { $state.Updating = $false }
        Assert-Original

        # Glide.exe goes last. By the time this fails both forwarders have changed
        # and README.txt was added. A second test fails after all files are in place.
        $held = [IO.File]::OpenRead((Join-Path $target $ExeName))
        try { Assert-Failure { Install-GlideFiles $zip $target } 'Glide.exe.*Rolled back' }
        finally { $held.Dispose() }
        Assert-Original
        $banner = 'Glide 1.2.30, protocol v2'
        Assert-Failure { Install-GlideFiles $zip $target } 'did not report version 1.2.3.*Rolled back'
        Assert-Original
        $state.BlockRestore = $true
        try { Assert-Failure { Install-GlideFiles $zip $target } 'Could not restore Glide.exe.*Recovery files' }
        finally { $state.Held.Dispose(); $state.BlockRestore = $false }
        $recovery = Get-ChildItem -LiteralPath $target -Directory -Filter '.install-*'
        $original = Join-Path $recovery.FullName 'old\Glide.exe'
        if ([IO.File]::ReadAllText($original) -ne 'old Glide.exe') { throw 'lost the original during rollback' }
        [IO.File]::Replace($original, (Join-Path $target $ExeName), [NullString]::Value)
        [IO.Directory]::Delete($recovery.FullName, $true)
        Assert-Original
        $banner = 'Glide 1.2.3 (abc123), protocol v2'
        if ((Install-GlideFiles $zip $target) -cne '1.2.3') { throw 'wrong version' }
        foreach ($name in $programs + 'README.txt') {
            if ([IO.File]::ReadAllText((Join-Path $target $name)) -cne "new $name") { throw "$name not installed" }
        }
    }
    if ($state.Cleanups -ne 1) { throw 'update cleanup must run once on success' }
    if ([IO.File]::ReadAllText((Join-Path $target 'personal.txt')) -ne 'old personal.txt') { throw 'unrelated file changed' }
    $lock.Dispose()
    if (Get-ChildItem -LiteralPath $target -Force -Filter '.*') { throw 'lock or staging files left behind' }

    $ConfigDir = Join-Path $work 'settings'
    $ConfigFile = Join-Path $ConfigDir 'config.json'
    $config = Read-ViewerConfig
    if (-not (Save-ViewerConfig $config)) { throw 'settings were not created' }
    $seedFile = Join-Path $ConfigDir ('glide-mldsa65-host-' + ('a' * 64) + '.dpapi')
    [IO.File]::WriteAllText($seedFile, 'fixture')
    [IO.File]::WriteAllText("$seedFile.123.tmp", 'partial')
    $config = Read-ViewerConfig
    if (Save-ViewerConfig $config) { throw 'rewrote unchanged settings' }
    $config.version = 2
    if (-not (Save-ViewerConfig $config)) { throw 'settings were not replaced' }
    $x = 'ab' * 32
    $gone = 'cd' * 32
    $broken = 'ef' * 32
    $entry = @{ mldsa65 = '01' * 32; required = $true; later = @{ n = 5 } }
    $fixture = @{ version = 1; pinned_hosts = @{ studio = @{ key = $x.ToUpperInvariant() } }; identityKeys = @{
        $x = $entry; $gone = $entry; $broken = @{ required = 1; future = 'unknown' }
    } }
    [IO.File]::WriteAllText($ConfigFile, (ConvertTo-Json -InputObject $fixture -Depth 8))
    $config = Read-ViewerConfig
    $before = ConvertTo-Json -InputObject $config.identityKeys -Depth 8
    $config.version = 2
    if (-not (Save-ViewerConfig $config)) { throw 'identity fixture not rewritten' }
    $config = Read-ViewerConfig
    if ((ConvertTo-Json -InputObject $config.identityKeys -Depth 8) -cne $before) {
        throw 'installer changed the identity map'
    }
    $newer = '{"version":2,"pinned_hosts":{"mac":"new"}}'
    [IO.File]::WriteAllText($ConfigFile, $newer)
    Assert-Failure { Save-ViewerConfig $config } 'changed during setup'
    if ([IO.File]::ReadAllText($ConfigFile) -cne $newer) { throw 'lost concurrent changes' }
    $config = Read-ViewerConfig
    $config.version = 3
    function Lock-ViewerConfig { throw 'lock denied' }
    Assert-Failure { Save-ViewerConfig $config } 'cannot lock'
    if ([IO.File]::ReadAllText($ConfigFile) -cne $newer) { throw 'wrote unlocked settings' }
    [IO.File]::WriteAllText($ConfigFile, '{')
    Assert-Failure { Read-ViewerConfig } 'cannot read'
    if ([IO.File]::ReadAllText($ConfigFile) -cne '{') { throw 'reset invalid settings' }
    if ([IO.File]::ReadAllText($seedFile) -cne 'fixture') { throw 'changed a signing key' }

    # Just the installer's settings cleanup, with a private log directory and no registry writes.
    $uninstall = $tree.Find({ param($n) $n -is [Management.Automation.Language.FunctionDefinitionAst] -and $n.Name -eq 'Uninstall-Viewer' }, $true)
    $cleanup = $uninstall.Body.Find({ param($n) $n -is [Management.Automation.Language.IfStatementAst] -and $n.Clauses[0].Item1.Extent.Text -eq '$Purge' }, $true)
    if (-not $cleanup) { throw 'no purge branch' }
    $local = $env:LOCALAPPDATA
    try {
        $env:LOCALAPPDATA = $work
        function Remove-ItemProperty {}
        function Info {}
        function Ok {}
        foreach ($Purge in $false, $true) {
            & ([scriptblock]::Create($cleanup.Extent.Text))
            foreach ($path in $seedFile, "$seedFile.123.tmp") {
                if ([IO.File]::Exists($path) -eq $Purge) { throw "unexpected key cleanup with Purge=$Purge" }
            }
        }
    } finally { $env:LOCALAPPDATA = $local }
} finally {
    $lock.Dispose()
    [IO.Directory]::Delete($work, $true)
}
"PowerShell $($PSVersionTable.PSVersion): install.ps1 upgrade checks passed"
