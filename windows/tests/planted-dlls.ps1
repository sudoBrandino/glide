# CI: which libraries planted beside Glide's three programs they load (#129). In a per-user install
# any program of the user's can write to that folder. It checks what `system32_imports!` and
# win::usb_setup::setup_main promise, on the exes releases ship:
#
# - glide-client.exe and glide-host.exe load none.
# - Glide.exe, the elevated USB setup step included, loads only the ones in $known: Windows' own
#   libraries ask for those while it starts, before any code of Glide's runs. Any other one fails:
#   a library Glide.exe is linked to is a bug; one that a new Windows image adds is for someone to
#   look at (docs/THREAT_MODEL.md, "Administrator approval on Windows").
#
# Two ways, because Windows maps the libraries a program starts with on several threads, and
# whoever asks for one first decides which folder it comes from. A bad one can lose that race in
# 199 starts of 200, as dxgi.dll did.
#
# - It reads who asks for what from the files themselves, which doesn't depend on that order, but
#   says nothing about what a library asks for by name while it starts.
# - It starts copies of the programs, Glide.exe 1000 times, in a new folder with a planted library
#   under the name of every one in System32. That library writes down who loaded it.
#   With dxgi.dll that found it in 8 jobs of 9; the first way in all of them.
#
# For a throwaway Windows machine without usbipd-win, run as administrator: a stand-in for
# usbipd-win lets the USB setup step go all the way, adding its firewall rule for real.
#
#   planted-dlls.ps1 -Dir folder\with\the\three\exes
param([Parameter(Mandatory)][string]$Dir)
$programs = 'Glide', 'glide-client', 'glide-host'
$known = @{ 'Glide' = 'rtworkq.dll', 'umpdc.dll'; 'glide-client' = @(); 'glide-host' = @() }
$ErrorActionPreference = 'Stop'
$from = (Resolve-Path $Dir).Path
$work = Join-Path ([IO.Path]::GetTempPath()) "glide-planted-$PID"
New-Item -ItemType Directory $work, "$work\app" | Out-Null
$mark = "$work\loaded.txt"
$sys = "$env:SystemRoot\System32"
$problems = [Collections.Generic.List[string]]::new()

# What an x64 exe or DLL says about itself: the libraries it is linked to (not the delay-loaded
# ones), whether Windows looks for those in System32 only, and the names it exports.
function Read-Program([string]$File) {
    $b = [IO.File]::ReadAllBytes($File)
    $h = [Reflection.PortableExecutable.PEReader]::new([IO.MemoryStream]::new($b)).PEHeaders
    $at = { param($rva) $s = $h.SectionHeaders[$h.GetContainingSectionIndex($rva)]; $rva - $s.VirtualAddress + $s.PointerToRawData }
    $text = { param($rva) $o = & $at $rva; [Text.Encoding]::ASCII.GetString($b, $o, [Array]::IndexOf($b, [byte]0, $o) - $o) }
    $dirs = $h.PEHeader
    $r = @{ Needs = @(); System32 = $false; Exports = @() }
    if ($rva = $dirs.ImportTableDirectory.RelativeVirtualAddress) {
        $r.Needs = @(for ($o = & $at $rva; $n = [BitConverter]::ToInt32($b, $o + 12); $o += 20) { (& $text $n).ToLower() }) | Select-Object -Unique
    }
    if ($rva = $dirs.LoadConfigTableDirectory.RelativeVirtualAddress) {
        # IMAGE_LOAD_CONFIG_DIRECTORY64: Size, and DependentLoadFlags with LOAD_LIBRARY_SEARCH_SYSTEM32.
        $o = & $at $rva
        $r.System32 = [BitConverter]::ToInt32($b, $o) -ge 80 -and ([BitConverter]::ToUInt16($b, $o + 78) -band 0x800) -ne 0
    }
    if ($rva = $dirs.ExportTableDirectory.RelativeVirtualAddress) {
        $o = & $at $rva
        $count = [BitConverter]::ToInt32($b, $o + 24)
        if ($count) { $o = & $at ([BitConverter]::ToInt32($b, $o + 32)); $r.Exports = @(foreach ($i in 0..($count - 1)) { & $text ([BitConverter]::ToInt32($b, $o + 4 * $i)) }) }
    }
    $r
}

# $Files and everything they are linked to, directly or not: file name -> Read-Program. Without the
# api-ms-/ext-ms- names, which Windows maps to System32 itself.
function Get-Linked([string[]]$Files) {
    $all = @{}
    $queue = [Collections.Generic.Queue[string]]::new($Files)
    while ($queue.Count) {
        $file = $queue.Dequeue()
        $name = (Split-Path $file -Leaf).ToLower()
        if ($all.ContainsKey($name)) { continue }
        $all[$name] = Read-Program $file
        $all[$name].Needs = @($all[$name].Needs | Where-Object { $_ -notmatch '^(api|ext)-ms-' })
        foreach ($n in $all[$name].Needs) { if (Test-Path "$sys\$n") { $queue.Enqueue("$sys\$n") } }
    }
    $all
}

# \KnownDlls: the libraries Windows takes from memory, whatever folder a program is in. The
# registry's list and what those are linked to.
$list = Get-ItemProperty 'HKLM:\SYSTEM\CurrentControlSet\Control\Session Manager\KnownDLLs'
$list = $list.PSObject.Properties | Where-Object { $_.Name -notlike 'PS*' -and (Test-Path "$sys\$($_.Value)" -PathType Leaf) } | ForEach-Object Value
$safe = (Get-Linked ($list | ForEach-Object { "$sys\$_" })).Keys

$plantable = @{}
foreach ($p in $programs) {
    $linked = Get-Linked "$from\$p.exe"
    foreach ($l in $linked.Keys) { if ($l -ne "$p.exe" -and $l -notin $safe) { $plantable[$l] = $linked[$l].Exports } }
    $open = @(foreach ($l in $linked.Keys) {
        if (-not $linked[$l].System32) { $linked[$l].Needs | Where-Object { $_ -notin $safe } | ForEach-Object { "$_ (for $l)" } }
    }) | Sort-Object
    "$p.exe: linked, directly or not, to $($linked.Count - 1) libraries. Can come from its folder: $(if ($open) { $open -join ', ' } else { 'none' })"
    if ($open) { $problems.Add("$p.exe is linked to libraries that can come from its folder: $($open -join ', ')") }
}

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
#[no_mangle]
pub extern "system" fn planted() -> usize { 0 }
'@ | Set-Content "$work\planted.rs"
# Everything the libraries above export, so that one planted under such a name loads and gets
# written down. Without that, Windows ends the program (0xC0000139) and nothing says why.
$exports = $plantable.Values | ForEach-Object { $_ } | Where-Object { $_ -match '^\w+$' -and $_ -notin 'DllMain', 'planted' } | Sort-Object -Unique -CaseSensitive
$exports | ForEach-Object { "/EXPORT:$_=planted" } | Set-Content "$work\exports.rsp"
"the planted library has the $(@($exports).Count) exports of $($plantable.Keys | Sort-Object)"
# crt-static: vcruntime140.dll is planted too, and a planted library that needs it doesn't load.
rustc --crate-type cdylib --crate-name planted -C target-feature=+crt-static -C "link-arg=@$work\exports.rsp" -o "$work\planted.dll" "$work\planted.rs"
if ($LASTEXITCODE) { throw 'can''t build the planted library' }
# A program that does load one from its folder, so that "none" means something.
@'
#[link(name = "kernel32")]
extern "system" { fn LoadLibraryA(name: *const u8) -> isize; }
fn main() { std::process::exit((unsafe { LoadLibraryA(b"version.dll\0".as_ptr()) } == 0) as i32) }
'@ | Set-Content "$work\control.rs"
rustc --crate-name control -C target-feature=+crt-static -o "$work\control.exe" "$work\control.rs"
if ($LASTEXITCODE) { throw 'can''t build the control program' }

# Starts $Program.exe $Runs times. Prints how each ended and the planted libraries it loaded, and
# notes a problem if one isn't in $known or the exit code isn't $Want.
function Test-Program([string]$Program, [string]$What, [string[]]$Arguments, [int]$Want = 0, [int]$Runs = 1, [string[]]$Allowed = $known[$Program]) {
    $What = "$Program.exe, $What"
    $seen = [ordered]@{}
    $start = [Diagnostics.ProcessStartInfo]::new("$work\app\$Program.exe", [string[]]$Arguments)
    $start.UseShellExecute = $false
    $start.RedirectStandardOutput = $start.RedirectStandardError = $true
    foreach ($i in 1..$Runs) {
        Remove-Item $mark -ErrorAction Ignore
        $p = [Diagnostics.Process]::Start($start)
        $out, $err = $p.StandardOutput.ReadToEndAsync(), $p.StandardError.ReadToEndAsync()
        if (-not $p.WaitForExit(60000)) { $p.Kill(); throw "${What}: hung" }
        # Only its own: it may have started another program.
        $loaded = @(Get-Content $mark -ErrorAction Ignore | Where-Object { $_.StartsWith("$($Program.ToLower()).exe ") } | ForEach-Object { $_.Split(' ')[1] } | Sort-Object -Unique)
        $key = "exit $($p.ExitCode) (0x$('{0:X8}' -f $p.ExitCode)), loaded from its folder: $(if ($loaded) { $loaded } else { 'none' })"
        if (-not $seen.Contains($key)) { $seen[$key] = @{ Runs = 0; Exit = $p.ExitCode; Loaded = $loaded; Out = $out.Result + $err.Result } }
        $seen[$key].Runs++
    }
    foreach ($key in $seen.Keys) {
        $s = $seen[$key]
        "${What}: $($s.Runs) of $Runs runs: $key"
        $s.Out -split '\r?\n' | Where-Object { $_ } | Select-Object -First 5 | ForEach-Object { "  $_" }
        $new = @($s.Loaded | Where-Object { $_ -notin $Allowed })
        if ($new) { $problems.Add("${What}: loaded from its folder, and not known: $new ($($s.Runs) of $Runs runs)") }
        if ($s.Exit -ne $Want) { $problems.Add("${What}: exit $($s.Exit), not $Want ($($s.Runs) of $Runs runs)") }
    }
}

$env:GLIDE_PLANTED_MARK = $mark
try {
    foreach ($p in $programs) { Copy-Item "$from\$p.exe" "$work\app" }
    Copy-Item "$work\control.exe" "$work\app"
    foreach ($p in $programs) { Test-Program $p 'nothing planted, --version' '--version' }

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
    Test-Program 'control' 'planted' '-' -Allowed 'version.dll'
    if (-not (Select-String -Path $mark -Pattern 'control.exe version.dll' -SimpleMatch -Quiet)) { throw 'the control program loaded no planted library' }

    Test-Program 'Glide' 'planted, --version' '--version' -Runs 1000
    foreach ($p in 'glide-client', 'glide-host') { Test-Program $p 'planted, --version' '--version' -Runs 100 }

    # Where the installer puts usbipd.exe, and the service that names it (never started).
    $usbipd = "$env:ProgramFiles\usbipd-win\usbipd.exe"
    if ((Test-Path $usbipd) -or (Get-Service usbipd -ErrorAction SilentlyContinue)) { throw 'usbipd-win is installed here' }
    New-Item -ItemType Directory (Split-Path $usbipd) | Out-Null
    Copy-Item "$env:SystemRoot\System32\where.exe" $usbipd
    New-Service usbipd -BinaryPathName "`"$usbipd`" server" -StartupType Manual | Out-Null
    Test-Program 'Glide' 'planted, the USB setup step (rule)' '--usb-setup', '--rule', 'block'
    if (@(Get-NetFirewallRule -DisplayName 'Glide: keep usbipd local').Count -ne 1) { throw 'the USB setup step added no rule' }
    # 7: the stand-in turns "unbind" down (usb::setup::EXIT_UNBIND_FAILED), so it was run.
    Test-Program 'Glide' 'planted, the USB setup step (unbind)' '--usb-setup', '--unbind-all' -Want 7
} finally {
    $env:GLIDE_PLANTED_MARK = $null
}
if ($problems) { throw ($problems -join "`n") }
