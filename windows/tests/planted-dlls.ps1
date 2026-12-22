# CI: Glide.exe loads no library from its own folder, which any program of the user's can write to
# in a per-user install (#129): neither the ones it is linked to (build.rs, src/bin/glide.rs) nor
# the ones the elevated USB setup step loads while it runs (win::usb_setup::setup_main).
#
# It copies Glide.exe to a new folder, puts a library that leaves a mark there under the name of
# every library in System32, and runs it. For a throwaway Windows machine without usbipd-win: the
# USB setup step then stops before it changes anything.
#
#   planted-dlls.ps1 -Exe path\to\Glide.exe
param([Parameter(Mandatory)][string]$Exe)
$ErrorActionPreference = 'Stop'
$dir = Join-Path ([IO.Path]::GetTempPath()) "glide-planted-$PID"
New-Item -ItemType Directory $dir, "$dir\app", "$dir\app\Glide.exe.local" | Out-Null
$mark = "$dir\loaded.txt"

@'
use std::{ffi::c_void, io::Write};
#[no_mangle]
pub extern "system" fn DllMain(_: *mut c_void, reason: u32, _: *mut c_void) -> i32 {
    if reason == 1 {
        if let Some(p) = std::env::var_os("GLIDE_PLANTED_MARK") {
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(p) {
                let _ = writeln!(f, "a planted library ran");
            }
        }
    }
    1
}
'@ | Set-Content "$dir\planted.rs"
rustc --crate-type cdylib --crate-name planted -o "$dir\planted.dll" "$dir\planted.rs"
if ($LASTEXITCODE) { throw 'can''t build the planted library' }

function Invoke-Glide([string]$What, [string[]]$Arguments, [int]$Want) {
    $p = Start-Process "$dir\app\Glide.exe" -ArgumentList $Arguments -NoNewWindow -PassThru `
        -RedirectStandardOutput "$dir\out.txt" -RedirectStandardError "$dir\err.txt"
    $null = $p.Handle  # keep the handle so ExitCode is available after exit
    if (-not $p.WaitForExit(60000)) { $p.Kill(); throw "${What}: Glide.exe hung" }
    "${What}: exit $($p.ExitCode) (0x$('{0:X8}' -f $p.ExitCode))"
    Get-Content "$dir\out.txt", "$dir\err.txt" | Select-Object -First 5 | ForEach-Object { "  $_" }
    if ($p.ExitCode -ne $Want) { throw "${What}: expected exit $Want" }
    if (Test-Path $mark) { throw "${What}: Glide.exe loaded a library planted in its folder" }
}

$env:GLIDE_PLANTED_MARK = $mark
try {
    # The mark works: a program that loads the library by path leaves it.
    Add-Type -Namespace Planted -Name Native -MemberDefinition '[DllImport("kernel32.dll", CharSet = CharSet.Unicode)] public static extern IntPtr LoadLibrary(string name);'
    if ([Planted.Native]::LoadLibrary("$dir\planted.dll") -eq [IntPtr]::Zero -or -not (Test-Path $mark)) { throw 'the planted library leaves no mark' }
    Remove-Item $mark

    Copy-Item $Exe "$dir\app\Glide.exe"
    Invoke-Glide 'nothing planted, --version' '--version' 0

    $names = Get-ChildItem "$env:SystemRoot\System32\*.dll" | ForEach-Object Name
    # Where a Glide.exe.local folder would redirect the themed common controls to.
    $sxs = Get-ChildItem "$env:SystemRoot\WinSxS" -Directory -Filter 'amd64_microsoft.windows.common-controls_*' | ForEach-Object Name
    # Hard links, for speed: NTFS allows 1024 per file, so a new copy for every 1000.
    $links = 0
    foreach ($n in $names) {
        foreach ($to in "$dir\app\$n", "$dir\app\Glide.exe.local\$n") {
            if ($links % 1000 -eq 0) { $from = "$dir\planted-$links.dll"; Copy-Item "$dir\planted.dll" $from }
            New-Item -ItemType HardLink $to -Target $from | Out-Null
            $links++
        }
    }
    foreach ($s in $sxs) {
        New-Item -ItemType Directory "$dir\app\Glide.exe.local\$s" | Out-Null
        Copy-Item "$dir\planted.dll" "$dir\app\Glide.exe.local\$s\comctl32.dll"
    }
    "planted $($names.Count) libraries"
    Invoke-Glide 'planted, --version' '--version' 0
    # 4: usbipd-win isn't installed (usb::setup::EXIT_NO_USBIPD), found out after reading the firewall.
    Invoke-Glide 'planted, the USB setup step' '--usb-setup', '--rule', 'block' 4
    'Glide.exe loaded nothing from its own folder'
} finally {
    $env:GLIDE_PLANTED_MARK = $null
}
