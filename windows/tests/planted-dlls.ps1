# CI: which libraries planted beside Glide's three programs they load (#129). In a per-user install
# any program of the user's can write to that folder. It checks what `system32_imports!` and
# win::usb_setup::setup_main promise, on the exes releases ship:
#
# - glide-client.exe and glide-host.exe load none.
# - Glide.exe loads none of the libraries it is linked to. Windows' own libraries can still pick up
#   ones *they* need while the program starts, before any code of Glide's; those are listed.
# - The elevated USB setup step loads none beyond the ones every start of Glide.exe does.
#
# It copies them to a new folder and puts a library there that writes down who loaded it, under the
# name of every library in System32. For a throwaway Windows machine with Visual Studio (dumpbin)
# and without usbipd-win, run as administrator: a stand-in for usbipd-win lets the USB setup step
# go all the way, adding its firewall rule for real.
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
#[link(name = "kernel32")]
extern "system" {
    fn GetModuleFileNameW(module: *mut c_void, name: *mut u16, len: u32) -> u32;
}
#[no_mangle]
pub extern "system" fn DllMain(module: *mut c_void, reason: u32, _: *mut c_void) -> i32 {
    if reason == 1 {
        if let Some(p) = std::env::var_os("GLIDE_PLANTED_MARK") {
            if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(p) {
                let path = |m| {
                    let mut name = [0u16; 1024];
                    let n = unsafe { GetModuleFileNameW(m, name.as_mut_ptr(), 1024) };
                    let path = String::from_utf16_lossy(&name[..n as usize]);
                    path.rsplit('\\').next().unwrap_or_default().to_lowercase()
                };
                let _ = f.write_all(format!("{} {}\n", path(std::ptr::null_mut()), path(module)).as_bytes());
            }
        }
    }
    1
}
'@ | Set-Content "$work\planted.rs"
# crt-static: vcruntime140.dll is planted too, and a planted library that needs it doesn't load.
rustc --crate-type cdylib --crate-name planted -C target-feature=+crt-static -o "$work\planted.dll" "$work\planted.rs"
if ($LASTEXITCODE) { throw 'can''t build the planted library' }
# A program that does load one from its folder, so that "none" means something.
@'
#[link(name = "kernel32")]
extern "system" { fn LoadLibraryA(name: *const u8) -> isize; }
fn main() { std::process::exit((unsafe { LoadLibraryA(b"version.dll\0".as_ptr()) } == 0) as i32) }
'@ | Set-Content "$work\control.rs"
rustc --crate-name control -C target-feature=+crt-static -o "$work\control.exe" "$work\control.rs"
if ($LASTEXITCODE) { throw 'can''t build the control program' }
$dumpbin = (Get-ChildItem "$env:ProgramFiles*\Microsoft Visual Studio\*\*\VC\Tools\MSVC\*\bin\Hostx64\x64\dumpbin.exe" | Select-Object -First 1).FullName
if (-not $dumpbin) { throw 'needs dumpbin.exe' }

function Invoke-Glide([string]$Program, [string]$What, [string[]]$Arguments, [int]$Want) {
    $p = Start-Process "$work\app\$Program.exe" -ArgumentList $Arguments -NoNewWindow -PassThru `
        -RedirectStandardOutput "$work\out.txt" -RedirectStandardError "$work\err.txt"
    $What = "$Program.exe, $What"
    $null = $p.Handle  # keep the handle so ExitCode is available after exit
    if (-not $p.WaitForExit(60000)) { $p.Kill(); throw "${What}: hung" }
    "${What}: exit $($p.ExitCode) (0x$('{0:X8}' -f $p.ExitCode))"
    Get-Content "$work\out.txt", "$work\err.txt" | Select-Object -First 5 | ForEach-Object { "  $_" }
    if ($p.ExitCode -ne $Want) { throw "${What}: expected exit $Want" }
}

# The planted libraries that $Program.exe has loaded since the last call.
function Get-Loaded([string]$Program) {
    if (-not (Test-Path $mark)) { return }
    Get-Content $mark | Where-Object { $_.StartsWith("$($Program.ToLower()).exe ") } | ForEach-Object { $_.Split(' ')[1] } | Sort-Object -Unique
    Remove-Item $mark
}

$env:GLIDE_PLANTED_MARK = $mark
try {
    foreach ($p in $programs) { Copy-Item "$from\$p.exe" "$work\app" }
    Copy-Item "$work\control.exe" "$work\app"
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
    Invoke-Glide 'control' 'planted' '-' 0
    if ('version.dll' -notin @(Get-Loaded 'control')) { throw 'the control program loaded no planted library' }

    # More than once: Windows loads libraries on several threads, so the order can vary.
    $atStart = @()
    foreach ($p in $programs) {
        $linked = & $dumpbin /dependents "$work\app\$p.exe" | Where-Object { $_ -match '^\s+(\S+\.dll)\s*$' } | ForEach-Object { $matches[1].ToLower() }
        if ('kernel32.dll' -notin $linked) { throw "can't read what $p.exe is linked to" }
        $loaded = @()
        foreach ($i in 1..10) { Invoke-Glide $p "planted, --version, run $i" '--version' 0; $loaded += @(Get-Loaded $p) }
        $loaded = @($loaded | Sort-Object -Unique)
        $bad = @($loaded | Where-Object { $p -ne 'Glide' -or $_ -in $linked })
        if ($bad) { throw "$p.exe loaded from its folder: $bad" }
        "$p.exe: none of the $(@($linked).Count) libraries it is linked to came from its folder; others that did: $(if ($loaded) { $loaded } else { 'none' })"
        if ($p -eq 'Glide') { $atStart = $loaded }
    }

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
    $more = @(Get-Loaded 'glide' | Where-Object { $_ -notin $atStart })
    if ($more) { throw "the USB setup step loaded from Glide.exe's folder: $more" }
    'the USB setup step loaded no others'
} finally {
    $env:GLIDE_PLANTED_MARK = $null
}
