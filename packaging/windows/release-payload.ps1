# The ZIP and MSI have different builds with the same filenames. Compare the downloaded
# payloads to their own post-signing inputs, including on unsigned dry runs. Emit one
# deterministic line for a job output, never another file in the release.
param(
    [Parameter(Mandatory)][string]$ZipDir,
    [Parameter(Mandatory)][string]$MsiDir
)
$ErrorActionPreference = 'Stop'
$hashes = [ordered]@{}
function Add-Programs([string]$Package, [string]$Dir, [string[]]$Names) {
    $files = @(Get-ChildItem -LiteralPath $Dir -Force -File -Recurse -Filter '*.exe')
    if ($files.Count -ne $Names.Count -or (Compare-Object $Names $files.Name)) {
        throw "$Package has unexpected programs in $Dir (expected $Names, found $($files.Name))"
    }
    foreach ($name in $Names) {
        $file = $files | Where-Object Name -eq $name
        $hashes["$Package/$name"] = (Get-FileHash -Algorithm SHA256 -LiteralPath $file.FullName).Hash
    }
}
$ordinary = 'Glide.exe', 'glide-client.exe', 'glide-host.exe'
Add-Programs 'zip' $ZipDir $ordinary
Add-Programs 'msi' $MsiDir ($ordinary + 'glide-secure.exe')
$hashes | ConvertTo-Json -Compress
