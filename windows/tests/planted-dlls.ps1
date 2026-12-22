# CI: Glide.exe, glide-client.exe and glide-host.exe don't load the libraries they are linked to
# from their own folder, which any program of the user's can write to in a per-user install (#129;
# build.rs, `system32_imports!`), and the elevated USB setup step loads none from there while it
# runs either (win::usb_setup::setup_main).
#
# It copies them to a new folder, puts a library that leaves a mark there under the name of
# every library in System32, and runs them. For a throwaway Windows machine without usbipd-win, run
# as administrator: a stand-in for usbipd-win lets the USB setup step go all the way, adding its
# firewall rule for real.
#
#   planted-dlls.ps1 -Dir folder\with\the\three\exes
param([Parameter(Mandatory)][string]$Dir)
$programs = 'Glide', 'glide-client', 'glide-host'
$ErrorActionPreference = 'Stop'
$from = (Resolve-Path $Dir).Path
$work = Join-Path ([IO.Path]::GetTempPath()) "glide-planted-$PID"
New-Item -ItemType Directory $work, "$work\app" | Out-Null
$mark = "$work\loaded.txt"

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
'@ | Set-Content "$work\planted.rs"
rustc --crate-type cdylib --crate-name planted -o "$work\planted.dll" "$work\planted.rs"
if ($LASTEXITCODE) { throw 'can''t build the planted library' }

function Invoke-Glide([string]$Program, [string]$What, [string[]]$Arguments, [int]$Want) {
    $p = Start-Process "$work\app\$Program.exe" -ArgumentList $Arguments -NoNewWindow -PassThru `
        -RedirectStandardOutput "$work\out.txt" -RedirectStandardError "$work\err.txt"
    $What = "$Program.exe, $What"
    $null = $p.Handle  # keep the handle so ExitCode is available after exit
    if (-not $p.WaitForExit(60000)) { $p.Kill(); throw "${What}: hung" }
    "${What}: exit $($p.ExitCode) (0x$('{0:X8}' -f $p.ExitCode))"
    Get-Content "$work\out.txt", "$work\err.txt" | Select-Object -First 5 | ForEach-Object { "  $_" }
    if ($p.ExitCode -ne $Want) { throw "${What}: expected exit $Want" }
    if (Test-Path $mark) { throw "${What}: loaded a library planted in its folder" }
}

$env:GLIDE_PLANTED_MARK = $mark
try {
    # The mark works: a program that loads the library by path leaves it.
    Add-Type -Namespace Planted -Name Native -MemberDefinition '[DllImport("kernel32.dll", CharSet = CharSet.Unicode)] public static extern IntPtr LoadLibrary(string name);'
    if ([Planted.Native]::LoadLibrary("$work\planted.dll") -eq [IntPtr]::Zero -or -not (Test-Path $mark)) { throw 'the planted library leaves no mark' }
    Remove-Item $mark

    foreach ($p in $programs) { Copy-Item "$from\$p.exe" "$work\app" }
    foreach ($p in $programs) { Invoke-Glide $p 'nothing planted, --version' '--version' 0 }

    $names = Get-ChildItem "$env:SystemRoot\System32\*.dll" | ForEach-Object Name
    # Where a <program>.exe.local folder would redirect the themed common controls to.
    $sxs = Get-ChildItem "$env:SystemRoot\WinSxS" -Directory -Filter 'amd64_microsoft.windows.common-controls_*' | ForEach-Object Name
    # Hard links, for speed: NTFS allows 1024 per file, so a new copy for every 1000.
    $folders = @("$work\app") + ($programs | ForEach-Object { "$work\app\$_.exe.local" })
    New-Item -ItemType Directory $folders[1..3] | Out-Null
    $links = 0
    foreach ($n in $names) {
        foreach ($f in $folders) {
            if ($links % 1000 -eq 0) { $dll = "$work\planted-$links.dll"; Copy-Item "$work\planted.dll" $dll }
            New-Item -ItemType HardLink "$f\$n" -Target $dll | Out-Null
            $links++
        }
    }
    foreach ($s in $sxs) {
        foreach ($f in $folders[1..3]) {
            New-Item -ItemType Directory "$f\$s" | Out-Null
            Copy-Item "$work\planted.dll" "$f\$s\comctl32.dll"
        }
    }
    "planted $($names.Count) libraries"
    foreach ($p in $programs) { Invoke-Glide $p 'planted, --version' '--version' 0 }

    # Where the installer puts usbipd.exe, and the service that names it (never started).
    $usbipd = "$env:ProgramFiles\usbipd-win\usbipd.exe"
    if ((Test-Path $usbipd) -or (Get-Service usbipd -ErrorAction SilentlyContinue)) { throw 'usbipd-win is installed here' }
    New-Item -ItemType Directory (Split-Path $usbipd) | Out-Null
    Copy-Item "$env:SystemRoot\System32\where.exe" $usbipd
    New-Service usbipd -BinaryPathName "`"$usbipd`" server" -StartupType Manual | Out-Null
    Invoke-Glide 'Glide' 'planted, the USB setup step (rule)' '--usb-setup', '--rule', 'block' 0
    if (@(Get-NetFirewallRule -DisplayName 'Glide: keep usbipd local').Count -ne 1) { throw 'the USB setup step added no rule' }
    # 7: the stand-in turns "unbind" down (usb::setup::EXIT_UNBIND_FAILED), so it was run.
    Invoke-Glide 'Glide' 'planted, the USB setup step (unbind)' '--usb-setup', '--unbind-all' 7
    'nothing was loaded from the programs'' own folder'
} finally {
    $env:GLIDE_PLANTED_MARK = $null
}
