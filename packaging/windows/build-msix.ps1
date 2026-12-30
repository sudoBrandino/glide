<#
Builds Glide_<arch>.msix, the Microsoft Store package (packaging/windows/msix), with the Windows
SDK's makepri and makeappx. Runs on Windows (CI's msix job; the Store submission).

  pwsh packaging/windows/build-msix.ps1 [-OutDir DIR] [-ExeDir DIR] [-Arch x64|arm64]
      [-IdentityName NAME] [-Publisher CN=...] [-PublisherDisplayName NAME] [-DisplayName NAME]
      [-StoreVersion A.B.C.0] [-SideloadTest]

  -OutDir   where the MSIX goes (default: $env:GLIDE_RELEASE_OUT, else dist\release\<version>,
            like tools/release.sh)
  -ExeDir   folder with Glide.exe (default: <OutDir>\windows, where tools/release.sh
            viewer-build puts it). Only Glide.exe is packed. Its architecture must match
            -Arch and its product version must match VERSION, even with -StoreVersion.
  -IdentityName, -Publisher, -PublisherDisplayName
            the package identity from Partner Center (Product identity). Defaults:
            $env:MSIX_IDENTITY_NAME, $env:MSIX_PUBLISHER, $env:MSIX_PUBLISHER_DISPLAY_NAME, else
            placeholders: such a package installs for testing but is not Store-ready.
  -DisplayName  the app's name (default: $env:MSIX_DISPLAY_NAME, else Glide); it must be a
            name reserved in Partner Center.
  -StoreVersion  the package version. Default from VERSION (ConvertTo-StoreVersion):
            X.Y.Z -> (X+1).Y.(Z*100+99).0 and X.Y.Z-rc.N -> (X+1).Y.(Z*100+N).0 (N 1-98). The
            Store rejects Major 0 and keeps Revision (the fourth part) for itself, X+1 keeps
            versions rising past Glide 1.0.0, and a release candidate sorts before its release,
            which installs over it. An override must have Major >= 1 and Revision 0.
  -TestStoreVersions  check ConvertTo-StoreVersion against its table and exit (CI runs it; needs
            nothing but PowerShell 7, on any OS).
  -SideloadTest  CI only (needs an administrator): install a copy, signed with a throwaway
            self-signed certificate for -Publisher, check it, and remove both. The MSIX in
            -OutDir stays unsigned and unchanged.

The MSIX is unsigned: the Store signs what it publishes. makeappx validates the manifest
against the SDK's schemas while packing, and the result is unpacked again and checked
(contents, Glide.exe's hash, identity, no signature).
#>
[CmdletBinding()]
param(
    [string]$OutDir,
    [string]$ExeDir,
    [string]$IdentityName,
    [string]$Publisher,
    [string]$PublisherDisplayName,
    [string]$DisplayName,
    [ValidateSet('x64', 'arm64')]
    [string]$Arch = 'x64',
    [string]$StoreVersion,
    [switch]$SideloadTest,
    [switch]$TestStoreVersions
)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
. (Join-Path $PSScriptRoot 'package.ps1')

$Root = (Resolve-Path -LiteralPath (Join-Path $PSScriptRoot '..\..')).Path
$MsixDir = Join-Path $PSScriptRoot 'msix'
$ManifestTemplate = Join-Path $MsixDir 'AppxManifest.xml.in'
$PriConfig = Join-Path $MsixDir 'priconfig.xml'
$AssetsDir = Join-Path $MsixDir 'Assets'

# Placeholders: a package with these installs (sideloaded) but the Store refuses it.
$PlaceholderIdentityName = 'Placeholder.GlideRemoteDesktop'
$PlaceholderPublisher = 'CN=00000000-0000-0000-0000-000000000000'
$PlaceholderPublisherDisplayName = 'Glide (Placeholder Publisher)'

# X.Y.Z[-rc.N] -> the package version (MICROSOFT_STORE.md, Package version). The pre-release goes
# into Build, since the Store keeps Revision: N for -rc.N, 99 for the release itself, so
# 0.9.0-rc.1 < 0.9.0-rc.2 < 0.9.0 < 0.9.1-rc.1, and no two VERSIONs share a package version.
function ConvertTo-StoreVersion([string]$v) {
    if ($v -cnotmatch '^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(?:-([0-9A-Za-z.-]+))?\z') { throw "VERSION '$v' is not X.Y.Z[-rc.N]" }
    $x, $y, $z, $pre = [int]$Matches[1], [int]$Matches[2], [int]$Matches[3], $Matches[4]
    if ($x -gt 65534 -or $y -gt 65535) { throw "VERSION '$v': MAJOR+1 or MINOR over 65535" }
    $n = 99
    if ($pre) {
        # Exactly rc.N, lower case, N 1-98 without a leading zero (99 is the release itself).
        if ($pre -cnotmatch '^rc\.([1-9]\d?)$' -or [int]$Matches[1] -gt 98) {
            throw "VERSION '$v': the Store package takes only -rc.N (N 1-98) as a pre-release"
        }
        $n = [int]$Matches[1]
    }
    if ($z -gt 654) { throw "VERSION '$v': PATCH over 654 doesn't fit the package version" }
    '{0}.{1}.{2}.0' -f ($x + 1), $y, ($z * 100 + $n)
}

function Get-StoreVersion([string]$Version, [string]$Override) {
    if (-not $Override) { return ConvertTo-StoreVersion $Version }
    if ($Override -cnotmatch '^[0-9]{1,5}(?:\.[0-9]{1,5}){3}\z') {
        throw "package version '$Override' is not A.B.C.0"
    }
    $parts = [int[]]$Override.Split('.')
    if ($parts -gt 65535) { throw "package version $Override has a part over 65535" }
    if ($parts[0] -eq 0) { throw "package version $Override has Major 0, which the Store rejects" }
    if ($parts[3] -ne 0) { throw "package version $Override must have Revision 0 for the Store" }
    $parts -join '.'
}

if ($TestStoreVersions) {
    $ok = @{
        '0.8.5' = '1.8.599.0'; '0.9.0-rc.1' = '1.9.1.0'; '0.9.0-rc.2' = '1.9.2.0'; '0.9.0-rc.10' = '1.9.10.0'
        '0.9.0-rc.98' = '1.9.98.0'; '0.9.0' = '1.9.99.0'; '0.9.1-rc.1' = '1.9.101.0'; '1.0.0' = '2.0.99.0'
        '1.2.3' = '2.2.399.0'; '0.10.654' = '1.10.65499.0'; '65534.65535.654' = '65535.65535.65499.0'
    }
    $bad = @('0.9.0-rc.0', '0.9.0-rc.99', '0.9.0-rc.01', '0.9.0-rc1', '0.9.0-RC.1', '0.9.0-Rc.1', '0.9.0-beta.1',
        '0.9.0-rc.1.1', '0.9.0-rc.', '0.9.655', '0.9', 'v0.9.0', '0.9.0 ', '',
        '65535.0.0', '1.65536.0', '01.0.0', '1.00.0', '1.0.01')
    $fail = 0
    foreach ($k in $ok.Keys) {
        $got = try { ConvertTo-StoreVersion $k } catch { "throws: $_" }
        if ($got -cne $ok[$k]) { Write-Host "FAIL $k -> $got (want $($ok[$k]))"; $fail++ }
    }
    foreach ($k in $bad) {
        $threw = $false
        try { [void](ConvertTo-StoreVersion $k) } catch { $threw = $true }
        if (-not $threw) { Write-Host "FAIL '$k' should be refused"; $fail++ }
    }
    if ((Get-StoreVersion '0.9.0' '00001.02.65535.0') -cne '1.2.65535.0') { throw 'wrong Store version override' }
    foreach ($v in '0.1.2.0', '1.2.3.1', '65536.0.0.0', '1.65536.0.0', '1.0.65536.0', '1.2.3', '1.2.3.0-rc.1') {
        try { [void](Get-StoreVersion '0.9.0' $v) } catch { continue }
        throw "Store version override '$v' should be refused"
    }
    # Each RC below its release, the release below the next patch's first RC.
    $order = '0.9.0-rc.1', '0.9.0-rc.2', '0.9.0-rc.98', '0.9.0', '0.9.1-rc.1', '0.9.1', '0.10.0-rc.1', '1.0.0-rc.1', '1.0.0'
    for ($i = 1; $i -lt $order.Count; $i++) {
        if ([version](ConvertTo-StoreVersion $order[$i - 1]) -ge [version](ConvertTo-StoreVersion $order[$i])) {
            Write-Host "FAIL $($order[$i - 1]) doesn't sort below $($order[$i])"; $fail++
        }
    }
    if ($fail) { exit 1 }
    Write-Host "ConvertTo-StoreVersion: $($ok.Count + $bad.Count) cases, overrides and order ok"
    exit 0
}

$Version = (Get-Content -LiteralPath (Join-Path $Root 'VERSION') -Raw).Trim()
$StoreVersion = Get-StoreVersion $Version $StoreVersion
$Arch = $Arch.ToLowerInvariant()

if (-not $IdentityName) { $IdentityName = if ($env:MSIX_IDENTITY_NAME) { $env:MSIX_IDENTITY_NAME } else { $PlaceholderIdentityName } }
if (-not $Publisher) { $Publisher = if ($env:MSIX_PUBLISHER) { $env:MSIX_PUBLISHER } else { $PlaceholderPublisher } }
if (-not $PublisherDisplayName) {
    $PublisherDisplayName = if ($env:MSIX_PUBLISHER_DISPLAY_NAME) { $env:MSIX_PUBLISHER_DISPLAY_NAME } else { $PlaceholderPublisherDisplayName }
}
if (-not $DisplayName) { $DisplayName = if ($env:MSIX_DISPLAY_NAME) { $env:MSIX_DISPLAY_NAME } else { 'Glide' } }
# The manifest schema's rules for Identity: Name is 3-50 of A-Z a-z 0-9 . -, Publisher a
# distinguished name (Partner Center's is CN=<GUID>).
if ($IdentityName -notmatch '^[A-Za-z0-9.-]{3,50}$') { throw "IdentityName '$IdentityName' is not 3-50 of A-Z a-z 0-9 . -" }
if ($Publisher -notmatch '^CN=.+' -or $Publisher.Length -gt 8192) { throw "Publisher '$Publisher' is not a distinguished name (CN=...)" }
foreach ($pair in @(@('PublisherDisplayName', $PublisherDisplayName), @('DisplayName', $DisplayName))) {
    if ($pair[1].Length -gt 256 -or $pair[1].Trim() -ne $pair[1]) { throw "$($pair[0]) '$($pair[1])' is over 256 characters or has outer spaces" }
}
$placeholders = @()
if ($IdentityName -eq $PlaceholderIdentityName) { $placeholders += 'IdentityName' }
if ($Publisher -eq $PlaceholderPublisher) { $placeholders += 'Publisher' }
if ($PublisherDisplayName -eq $PlaceholderPublisherDisplayName) { $placeholders += 'PublisherDisplayName' }
if ($placeholders) {
    Write-Host "identity: placeholder $($placeholders -join ', ') (not Store-ready; set MSIX_IDENTITY_NAME, MSIX_PUBLISHER and MSIX_PUBLISHER_DISPLAY_NAME from Partner Center)"
} else {
    Write-Host 'identity: Partner Center values (MSIX_IDENTITY_NAME, MSIX_PUBLISHER, MSIX_PUBLISHER_DISPLAY_NAME)'
}

if (-not $OutDir) {
    $OutDir = if ($env:GLIDE_RELEASE_OUT) { $env:GLIDE_RELEASE_OUT } else { Join-Path $Root "dist\release\$Version" }
}
New-Item -ItemType Directory -Force -Path $OutDir | Out-Null
$OutDir = (Resolve-Path -LiteralPath $OutDir).Path
if (-not $ExeDir) { $ExeDir = Join-Path $OutDir 'windows' }
Assert-GlideExecutable (Join-Path $ExeDir 'Glide.exe') $Arch $Version
$ExeDir = (Resolve-Path -LiteralPath $ExeDir).Path
$GlideExe = Join-Path $ExeDir 'Glide.exe'

# The full set generated by brand/scripts/build.mjs. Do not silently lose a
# scale or ship unrelated PNGs from a developer's Assets directory.
$Assets = @(
    foreach ($logo in 'StoreLogo', 'Square44x44Logo', 'Square71x71Logo', 'Square150x150Logo', 'Square310x310Logo', 'Wide310x150Logo') {
        foreach ($scale in 100, 125, 150, 200, 400) { "$logo.scale-$scale.png" }
    }
    foreach ($size in 16, 20, 24, 30, 32, 36, 40, 48, 60, 64, 72, 80, 96, 256) {
        foreach ($suffix in '', '_altform-unplated', '_altform-lightunplated') { "Square44x44Logo.targetsize-$size$suffix.png" }
    }
)
foreach ($name in $Assets) {
    $file = Join-Path $AssetsDir $name
    if (-not (Test-Path -LiteralPath $file -PathType Leaf)) { throw "no $file (run: python3 tools/make_icon.py --msix-only)" }
}

# A Windows SDK tool: the newest SDK's x64 build, else one on PATH.
function Find-SdkTool([string]$Name) {
    $pf86 = ${env:ProgramFiles(x86)}
    if ($pf86) {
        $bin = Join-Path $pf86 'Windows Kits\10\bin'
        if (Test-Path -LiteralPath $bin) {
            $sdks = Get-ChildItem -LiteralPath $bin -Directory | Where-Object Name -match '^\d+\.\d+\.\d+\.\d+$' |
                Sort-Object { [version]$_.Name } -Descending
            foreach ($sdk in $sdks) {
                $tool = Join-Path $sdk.FullName "x64\$Name"
                if (Test-Path -LiteralPath $tool) { return $tool }
            }
        }
    }
    $cmd = Get-Command $Name -CommandType Application -ErrorAction SilentlyContinue | Select-Object -First 1
    if ($cmd) { return $cmd.Source }
    throw "no $Name (install the Windows 10/11 SDK)"
}
function Get-Sha256([string]$Path) { (Get-FileHash -Algorithm SHA256 -LiteralPath $Path).Hash.ToLowerInvariant() }

$MakeAppx = Find-SdkTool 'makeappx.exe'
$MakePri = Find-SdkTool 'makepri.exe'
Write-Host "makeappx: $MakeAppx"
Write-Host "makepri:  $MakePri"

function New-UnsignedMsix([string]$Msix, [string]$Work) {
    # The package's files: Glide.exe, the licenses, the filled manifest, the logos (then resources.pri).
    $Stage = Join-Path $Work 'stage'
    New-Item -ItemType Directory -Force -Path (Join-Path $Stage 'Assets') | Out-Null
    $payload = @{
        'Glide.exe' = $GlideExe
        'THIRD_PARTY_NOTICES.txt' = Join-Path $Root 'THIRD_PARTY_NOTICES.txt'
    }
    foreach ($name in $Assets) { $payload["Assets\$name"] = Join-Path $AssetsDir $name }
    foreach ($name in $payload.Keys) { Copy-Item -LiteralPath $payload[$name] -Destination (Join-Path $Stage $name) }

    $fill = [ordered]@{
        '@IDENTITY_NAME@'          = $IdentityName
        '@PUBLISHER@'              = $Publisher
        '@VERSION@'                = $StoreVersion
        '@ARCH@'                   = $Arch
        '@DISPLAY_NAME@'           = $DisplayName
        '@PUBLISHER_DISPLAY_NAME@' = $PublisherDisplayName
    }
    $manifest = Get-Content -LiteralPath $ManifestTemplate -Raw
    foreach ($key in $fill.Keys) {
        if (-not $manifest.Contains($key)) { throw "AppxManifest.xml.in has no $key" }
    }
    # Only substitute tokens in the template, never in a Partner Center value.
    $manifest = $manifest -creplace '@[A-Z_]+@', {
        $key = $_.Value
        if (-not $fill.Contains($key)) { throw "unknown placeholder $key in AppxManifest.xml.in" }
        [Security.SecurityElement]::Escape($fill[$key])
    }
    $StageManifest = Join-Path $Stage 'AppxManifest.xml'
    [IO.File]::WriteAllText($StageManifest, $manifest, [Text.UTF8Encoding]::new($false))   # UTF-8, no BOM
    [void][xml](Get-Content -LiteralPath $StageManifest -Raw)   # well-formed after filling

    Write-Host "==> resources.pri"
    & $MakePri new /pr $Stage /cf $PriConfig /mn $StageManifest /of (Join-Path $Stage 'resources.pri') /o
    if ($LASTEXITCODE -ne 0) { throw "makepri failed (exit $LASTEXITCODE)" }

    $payload['resources.pri'] = Join-Path $Stage 'resources.pri'
    Write-Host "==> MSIX $StoreVersion ($Arch) from $ExeDir"
    & $MakeAppx pack /o /h SHA256 /d $Stage /p $Msix
    if ($LASTEXITCODE -ne 0) { throw "makeappx pack failed (exit $LASTEXITCODE)" }

    # Unpack what was packed and check it.
    $Verify = Join-Path $Work 'verify'
    & $MakeAppx unpack /o /p $Msix /d $Verify
    if ($LASTEXITCODE -ne 0) { throw "makeappx unpack failed (exit $LASTEXITCODE)" }
    $problems = @()
    foreach ($name in $payload.Keys) {
        $file = Join-Path $Verify $name
        if (-not (Test-Path -LiteralPath $file -PathType Leaf)) { $problems += "no $name" }
        elseif ((Get-Sha256 $file) -ne (Get-Sha256 $payload[$name])) { $problems += "$name differs from $($payload[$name])" }
    }
    # Only package metadata may accompany the payload. This also rules out
    # AppxSignature.p7x, the MSI forwarders and any nested helper executables.
    foreach ($file in Get-ChildItem -LiteralPath $Verify -Recurse -File -Force) {
        $name = [IO.Path]::GetRelativePath($Verify, $file.FullName)
        if (-not $payload.ContainsKey($name) -and $name -notin 'AppxManifest.xml', 'AppxBlockMap.xml', '[Content_Types].xml') {
            $problems += "unexpected file $name"
        }
    }
    if (-not (Test-Path -LiteralPath (Join-Path $Verify 'AppxBlockMap.xml') -PathType Leaf)) { $problems += 'no AppxBlockMap.xml' }
    $package = ([xml](Get-Content -LiteralPath (Join-Path $Verify 'AppxManifest.xml') -Raw)).Package
    $id = $package.Identity
    $want = [ordered]@{ Name = $IdentityName; Publisher = $Publisher; Version = $StoreVersion; ProcessorArchitecture = $Arch }
    foreach ($k in $want.Keys) {
        if ($id.GetAttribute($k) -cne $want[$k]) { $problems += "Identity $k is '$($id.GetAttribute($k))', expected '$($want[$k])'" }
    }
    if ($package.Properties.PublisherDisplayName -cne $PublisherDisplayName -or
        $package.Properties.DisplayName -cne $DisplayName -or
        $package.Applications.Application.VisualElements.DisplayName -cne $DisplayName) {
        $problems += 'app or publisher display name differs from the requested value'
    }
    if ($problems) { throw "the packed MSIX is wrong: $($problems -join '; ')" }
    Write-Host "verified: Glide.exe (SHA-256 $(Get-Sha256 $GlideExe)), resources.pri, $($Assets.Count) logos, identity, unsigned"
    $global:LASTEXITCODE = 0
}

function Test-Sideload([string]$Msix) {
    # Install a signed copy and take everything away again. Needs an administrator (the
    # certificate goes in LocalMachine\TrustedPeople). The MSIX in $OutDir is not touched.
    $admin = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)
    if (-not $admin) { throw '-SideloadTest needs an administrator (it trusts a throwaway certificate machine-wide)' }
    $existing = Get-AppxPackage -Name $IdentityName | Where-Object Publisher -eq $Publisher | Select-Object -First 1
    if ($existing) {
        throw "package $IdentityName ($Publisher) is already installed ($($existing.PackageFullName)); uninstall it before running -SideloadTest"
    }
    $SignTool = Find-SdkTool 'signtool.exe'
    Write-Host "signtool: $SignTool"
    $unsignedHash = Get-Sha256 $Msix
    $Work = Join-Path ([IO.Path]::GetTempPath()) ("glide-msix-test-" + [Guid]::NewGuid().ToString('N'))
    New-Item -ItemType Directory -Force -Path $Work | Out-Null
    $cert = $null
    $installed = $null
    $weInstalled = $false
    try {
        $TestMsix = Join-Path $Work "Glide_$Arch-sideload-test.msix"
        Copy-Item -LiteralPath $Msix -Destination $TestMsix

        Write-Host "==> sideload test: throwaway certificate $Publisher"
        $cert = New-SelfSignedCertificate -Type Custom -Subject $Publisher -KeyUsage DigitalSignature `
            -FriendlyName 'Glide MSIX sideload test (throwaway)' -CertStoreLocation 'Cert:\CurrentUser\My' `
            -NotAfter (Get-Date).AddDays(1) `
            -TextExtension @('2.5.29.37={text}1.3.6.1.5.5.7.3.3', '2.5.29.19={text}')
        $cer = Join-Path $Work 'sideload-test.cer'
        Export-Certificate -Cert $cert -FilePath $cer | Out-Null
        Import-Certificate -FilePath $cer -CertStoreLocation 'Cert:\LocalMachine\TrustedPeople' | Out-Null

        & $SignTool sign /fd SHA256 /sha1 $cert.Thumbprint /s My $TestMsix
        if ($LASTEXITCODE -ne 0) { throw "signtool sign failed (exit $LASTEXITCODE)" }

        Write-Host '==> Add-AppxPackage'
        Add-AppxPackage -Path $TestMsix
        $weInstalled = $true
        $installed = Get-AppxPackage -Name $IdentityName | Where-Object Publisher -eq $Publisher | Select-Object -First 1
        if (-not $installed) { throw "Get-AppxPackage finds no $IdentityName after Add-AppxPackage" }
        if ($installed.Version -ne $StoreVersion) { throw "installed version $($installed.Version), expected $StoreVersion" }
        if ("$($installed.Architecture)" -ne $Arch) { throw "installed architecture $($installed.Architecture), expected $Arch" }
        $installed | Format-List Name, PackageFullName, PackageFamilyName, Version, Architecture, InstallLocation, SignatureKind
        if (-not (Test-Path -LiteralPath (Join-Path $installed.InstallLocation 'Glide.exe'))) { throw "no Glide.exe in $($installed.InstallLocation)" }

        # The manifest's firewall rule (TCP 7421). Informational: how Windows names it varies.
        if (Get-Command Get-NetFirewallPortFilter -ErrorAction SilentlyContinue) {
            $rules = @(Get-NetFirewallPortFilter -Protocol TCP -ErrorAction SilentlyContinue |
                Where-Object { "$($_.LocalPort)" -eq '7421' } | Get-NetFirewallRule -ErrorAction SilentlyContinue)
            if ($rules.Count) {
                $rules | Format-Table DisplayName, Direction, Action, Profile, Enabled -AutoSize
            } else {
                Write-Warning 'no firewall rule for TCP 7421 found (the package''s rule may be named differently)'
            }
        } else {
            Write-Host 'Get-NetFirewallRule is not available: firewall rule not checked'
        }

        # Start Glide in the package, as the startup task would. A build machine may have no
        # interactive desktop: a failure here is reported, not fatal.
        if (Get-Command Invoke-CommandInDesktopPackage -ErrorAction SilentlyContinue) {
            try {
                Invoke-CommandInDesktopPackage -PackageFamilyName $installed.PackageFamilyName -AppId 'Glide' `
                    -Command (Join-Path $installed.InstallLocation 'Glide.exe') -Args '--background'
                Start-Sleep -Seconds 5
                $logs = @(
                    (Join-Path $env:LOCALAPPDATA "Packages\$($installed.PackageFamilyName)\LocalCache\Local\Glide\app.log"),
                    (Join-Path $env:LOCALAPPDATA 'Glide\app.log')
                )
                $log = $logs | Where-Object { Test-Path -LiteralPath $_ } | Select-Object -First 1
                if ($log) {
                    Write-Host "--- $log"
                    Get-Content -LiteralPath $log -Tail 40
                } else {
                    Write-Host 'no app.log (Glide may not have started without an interactive desktop)'
                }
            } catch {
                Write-Warning "Glide.exe --background in the package did not start: $($_.Exception.Message)"
            }
        }
        Write-Host 'sideload test passed'
    } finally {
        if ($weInstalled) {
            $toRemove = if ($installed) { $installed } else {
                Get-AppxPackage -Name $IdentityName | Where-Object Publisher -eq $Publisher | Select-Object -First 1
            }
            if ($toRemove) {
                Get-Process -Name Glide -ErrorAction SilentlyContinue |
                    Where-Object { $_.Path -and $_.Path.StartsWith($toRemove.InstallLocation, [StringComparison]::OrdinalIgnoreCase) } |
                    Stop-Process -Force -ErrorAction SilentlyContinue
                Remove-AppxPackage -Package $toRemove.PackageFullName -ErrorAction Continue
            }
        }
        if ($cert) {
            $myCert = Join-Path 'Cert:\CurrentUser\My' $cert.Thumbprint
            if (Test-Path -LiteralPath $myCert) { Remove-Item -Force -DeleteKey -ErrorAction Continue -LiteralPath $myCert }
            $trustedCert = Join-Path 'Cert:\LocalMachine\TrustedPeople' $cert.Thumbprint
            if (Test-Path -LiteralPath $trustedCert) { Remove-Item -Force -ErrorAction Continue -LiteralPath $trustedCert }
        }
        Remove-Item -Recurse -Force -ErrorAction SilentlyContinue -LiteralPath $Work
    }
    if (Get-AppxPackage -Name $IdentityName | Where-Object Publisher -eq $Publisher) {
        throw "sideload test cleanup left $IdentityName ($Publisher) installed"
    }
    if ((Get-Sha256 $Msix) -ne $unsignedHash) { throw "the sideload test changed $Msix" }
    $global:LASTEXITCODE = 0
}

$Msix = Join-Path $OutDir "Glide_$Arch.msix"
$Work = Join-Path ([IO.Path]::GetTempPath()) ("glide-msix-" + [Guid]::NewGuid().ToString('N'))
try {
    $candidate = Join-Path $Work "Glide_$Arch.msix"
    New-UnsignedMsix $candidate $Work
    if ($SideloadTest) { Test-Sideload $candidate }
    Publish-GlidePackage $candidate $Msix
} finally {
    Remove-Item -Recurse -Force -ErrorAction SilentlyContinue -LiteralPath $Work
}
Get-Item -LiteralPath $Msix | Format-Table Name, Length -AutoSize
Write-Host "wrote $Msix (unsigned; SHA-256 $(Get-Sha256 $Msix))"
