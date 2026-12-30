# pwsh -NoProfile -File windows/tests/test-release-files.ps1
# Negative tests only. No real packages, COM, signature lookup or program execution.
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$verify = Join-Path $PSScriptRoot 'release-files.ps1'
. (Join-Path $PSScriptRoot 'release-secure-msi.ps1')

function Expect-Rejection([string]$Reason, [scriptblock]$Check) {
    try {
        & $Check | Out-Null
    } catch {
        if (-not $_.Exception.Message.Contains($Reason)) { throw }
        return
    }
    throw "Did not reject: $Reason"
}

$zip = 'Glide.exe', 'glide-client.exe', 'glide-host.exe'
Expect-Rejection 'requires -Exe and -Msi' { & $verify -SecureScreens -Exe $zip }
Expect-Rejection 'requires -Exe and -Msi' { & $verify -SecureScreens -Msi fake.msi }
Expect-Rejection 'cannot be used with -Msix' { & $verify -SecureScreens -Exe $zip -Msi fake.msi -Msix fake.msix }
foreach ($bad in 'secure-probe.exe', 'glide-secure.exe', 'Glide.exe') {
    Expect-Rejection 'ordinary ZIP programs' { & $verify -SecureScreens -Msi fake.msi -Exe ($zip + $bad) }
}
Expect-Rejection 'ordinary ZIP programs' { & $verify -SecureScreens -Msi fake.msi -Exe $zip[0..1] }

$dir = New-Item -ItemType Directory (Join-Path ([IO.Path]::GetTempPath()) "glide-release-test-$([guid]::NewGuid())")
try {
    $paths = @($zip | ForEach-Object { Join-Path $dir.FullName $_ })
    $msi = Join-Path $dir.FullName 'fake.msi'
    foreach ($path in $paths + $msi) { [IO.File]::WriteAllText($path, 'ordinary') }
    [IO.File]::WriteAllText($paths[0], '\\.\pipe\GlideSecureBroker', [Text.Encoding]::Unicode)
    Expect-Rejection 'Glide.exe: contains' { & $verify -Exe $paths -Msi $msi -SecureScreens }
    [IO.File]::WriteAllText($paths[0], 'GLIDE-TEST-' + 'VERSION')
    Expect-Rejection 'built for tests' { & $verify -Exe $paths }
    Expect-Rejection 'built for tests' { & $verify -Exe $paths -Msi $msi -SecureScreens }
    [IO.File]::WriteAllText($paths[0], 'ordinary')
    [IO.File]::WriteAllText($msi, 'GlideSecureBroker')
    Expect-Rejection 'MSI: contains' { & $verify -Msi $msi }
    [IO.File]::WriteAllText($msi, 'secure-probe.exe')
    Expect-Rejection 'service test probe' { & $verify -Exe $paths -Msi $msi -SecureScreens }
} finally {
    Remove-Item -LiteralPath $dir.FullName -Force -Recurse
}

function Read-Rows($Table, $Columns) { $fixture[$Table] }
$fixture = @{
    Property = @(
        [pscustomobject]@{ Property = 'ProductVersion'; Value = '1.1.0' }
        [pscustomobject]@{ Property = 'ProductName'; Value = 'Glide' }
        [pscustomobject]@{ Property = 'ALLUSERS'; Value = '1' }
        [pscustomobject]@{ Property = 'UpgradeCode'; Value = '{B662162C-78E9-4C23-A6BC-57D227A3B362}' }
    )
    ServiceInstall = @(
        foreach ($suffix in 'Off', 'On') {
            foreach ($broker in $false, $true) {
                [pscustomobject]@{
                    Component_ = "SecureServices$suffix"
                    Name = if ($broker) { 'GlideSecureBroker' } else { 'GlideSecure' }
                    ServiceType = 16
                    StartType = if ($suffix -eq 'Off') { 4 } else { 2 }
                    StartName = if ($broker) { 'NT SERVICE\GlideSecureBroker' } else { '' }
                    Arguments = if ($broker) { '--broker' } else { '--service' }
                    Dependencies = if ($broker) { 'GlideSecure[~][~]' } else { 'EventLog[~][~]' }
                    Password = ''
                }
            }
        }
    )
    Directory = @(
        [pscustomobject]@{ Directory = 'SecureFolder'; Directory_Parent = 'ProgramFiles64Folder'; DefaultDir = 'SECURE~1|Glide Secure' }
        [pscustomobject]@{ Directory = 'SecureData'; Directory_Parent = 'SecureFolder'; DefaultDir = 'Data' }
    )
    CreateFolder = [pscustomobject]@{ Directory_ = 'SecureData'; Component_ = 'SecureDataFolder' }
    MsiLockPermissionsEx = [pscustomobject]@{ Table = 'CreateFolder'; LockObject = 'SecureData'; SDDLText = 'D:(A;;FA;;;WD)'; Condition = '' }
}
Expect-Rejection 'Property rows' { Assert-SecureMsi '1.1.1-rc.1' @() }
$fixture.Property += [pscustomobject]@{ Property = 'SECURE_START'; Value = '#2' }
Expect-Rejection 'Property rows' { Assert-SecureMsi '1.1.0' @() }
$fixture.ServiceInstall[0].StartType = 2
Expect-Rejection 'ServiceInstall rows' { Assert-ServiceRows }
$fixture.ServiceInstall[0].StartType = 4
$fixture.ServiceInstall[1].StartName = ''
Expect-Rejection 'ServiceInstall rows' { Assert-ServiceRows }
Expect-Rejection 'MsiLockPermissionsEx rows' { Assert-TrustRows }
$fixture.Directory[0].Directory_Parent = 'INSTALLFOLDER'
Expect-Rejection 'Directory rows' { Assert-TrustRows }

function Get-AuthenticodeSignature($LiteralPath) {
    [pscustomobject]@{
        Status = if ($LiteralPath -in 'NotSigned', 'HashMismatch') { $LiteralPath } else { 'Valid' }
        SignerCertificate = [pscustomobject]@{ Issuer = 'Test CA'; Subject = $LiteralPath }
    }
}
$ref = $env:GITHUB_REF
$event = $env:GITHUB_EVENT_NAME
$mode = $env:WINDOWS_SIGNING_MODE
try {
    $env:WINDOWS_SIGNING_MODE = $null
    $env:GITHUB_REF = 'refs/heads/test'
    Expect-Rejection 'Inconsistent release signatures' { Assert-ReleaseSignatures 'publisher', 'NotSigned' }
    Expect-Rejection 'Inconsistent release signatures' { Assert-ReleaseSignatures 'publisher', 'other' }
    Expect-Rejection 'Invalid release signature' { Assert-ReleaseSignatures 'HashMismatch' }
    $env:GITHUB_REF = 'refs/tags/v1.1.1'
    $env:GITHUB_EVENT_NAME = 'workflow_dispatch'
    $env:WINDOWS_SIGNING_MODE = 'dry-run'
    Assert-ReleaseSignatures 'NotSigned'
    $env:GITHUB_EVENT_NAME = 'push'
    Expect-Rejection 'Invalid release signature' { Assert-ReleaseSignatures 'NotSigned' }
    $env:WINDOWS_SIGNING_MODE = 'production'
    Expect-Rejection 'Invalid release signature' { Assert-ReleaseSignatures 'NotSigned' }
    $env:WINDOWS_SIGNING_MODE = 'override'
    Assert-ReleaseSignatures 'NotSigned', 'NotSigned'
    Expect-Rejection 'Inconsistent release signatures' { Assert-ReleaseSignatures 'publisher', 'NotSigned' }
} finally {
    $env:WINDOWS_SIGNING_MODE = $mode
    $env:GITHUB_EVENT_NAME = $event
    $env:GITHUB_REF = $ref
}
'Invalid release inputs rejected'
