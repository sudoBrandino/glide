# Shared by the MSI and MSIX builders. Read the PE headers and the version strings
# from windows/build.rs without running the program or requiring a signed build.
function Assert-GlideExecutable([string]$Path, [string]$Arch, [string]$Version) {
    if (-not (Test-Path -LiteralPath $Path -PathType Leaf)) {
        throw "no $Path (run: tools/release.sh viewer-build)"
    }
    $Path = (Resolve-Path -LiteralPath $Path).ProviderPath
    $stream = [IO.File]::OpenRead($Path)
    try {
        $headers = [Reflection.PortableExecutable.PEHeaders]::new($stream)
        $machine = @{ x64 = 'Amd64'; arm64 = 'Arm64' }[$Arch]
        if (-not $headers.IsExe -or $headers.IsDll -or $headers.CoffHeader.Machine -ne $machine) {
            throw "expected an $Arch executable, found $($headers.CoffHeader.Machine) ($($headers.CoffHeader.Characteristics))"
        }
        $info = [Diagnostics.FileVersionInfo]::GetVersionInfo($Path)
        if ($info.ProductName -cne 'Glide' -or $info.OriginalFilename -ine [IO.Path]::GetFileName($Path)) {
            throw "unexpected product '$($info.ProductName)' or original filename '$($info.OriginalFilename)'"
        }
        # The string includes -rc.N, unlike the numeric file version or MSI ProductVersion.
        if ($info.ProductVersion -cne $Version) {
            throw "product version '$($info.ProductVersion)' does not match VERSION '$Version'"
        }
    } catch {
        throw "${Path}: $_"
    } finally {
        $stream.Dispose()
    }
}

# Keep a previous good build until validation succeeds. TEMP may be on another
# drive, so copy to a sibling before replacing the destination in one rename.
function Publish-GlidePackage([string]$Source, [string]$Destination) {
    $pending = "$Destination.$([Guid]::NewGuid().ToString('N')).tmp"
    try {
        [IO.File]::Copy($Source, $pending)
        [IO.File]::Move($pending, $Destination, $true)
    } finally {
        [IO.File]::Delete($pending)
    }
}
