# CI: Glide's window is there also if whoever started Glide asked for a hidden one. Windows then goes by that the first
# time a program shows a window. Glide ran on without one, and opening it again only brought the invisible one forward.
#
#   started-hidden.ps1 -Exe dir\Glide.exe
#
# For a throwaway Windows machine: Glide enters itself into what starts at sign-in, and every Glide.exe is ended.
param([Parameter(Mandatory)][string]$Exe)
$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest
$Exe = (Resolve-Path $Exe).Path
$work = Join-Path ([IO.Path]::GetTempPath()) "glide-hidden-$PID"
$problems = [Collections.Generic.List[string]]::new()

function Stop-Glide { Get-Process Glide -ErrorAction SilentlyContinue | Stop-Process -Force -PassThru | Wait-Process -Timeout 30 }
function Start-Glide([string[]]$With, [string]$Style = 'Normal') {
    $how = @{ FilePath = $Exe; WindowStyle = $Style; PassThru = $true }
    if ($With) { $how.ArgumentList = $With }
    Start-Process @how
}
# Only a window that can be seen counts as a program's main window.
function Test-Window($Glide, [bool]$Open = $true, [int]$Seconds = 30) {
    $since = [Diagnostics.Stopwatch]::StartNew()
    do {
        $Glide.Refresh()
        if ($Glide.HasExited) { return $false }
        if (($Glide.MainWindowHandle -ne 0) -eq $Open) { return $true }
        Start-Sleep -Milliseconds 200
    } while ($since.Elapsed.TotalSeconds -lt $Seconds)
    $false
}
function Check([string]$What, [bool]$Ok) { if ($Ok) { "ok   $What" } else { "FAIL $What"; $problems.Add($What) } }

try {
    foreach ($with in @('--background'), @()) {
        $name = "started hidden$(if ($with) { ' as at sign-in' })"
        Stop-Glide
        Remove-Item $work -Recurse -Force -ErrorAction SilentlyContinue
        New-Item -ItemType Directory $work | Out-Null
        '{"open_at_signin": true}' | Set-Content "$work\config.json"
        $env:GLIDE_CONFIG_DIR = $work
        $glide = Start-Glide $with 'Hidden'
        Check "${name}: its window is there" (Test-Window $glide)
        # It goes on without a window, and a second start opens a new one.
        [void]$glide.CloseMainWindow()
        Check "${name}: closed" (Test-Window $glide $false)
        $second = Start-Glide
        Check "${name}: opened again" (Test-Window $glide)
        Check "${name}: still the same Glide" ($second.WaitForExit(30000) -and -not $glide.HasExited)
    }
} finally {
    Stop-Glide
    if ($problems.Count) { Get-ChildItem $work -Filter *.log -Recurse -ErrorAction SilentlyContinue | ForEach-Object { "--- $($_.Name)"; Get-Content $_ -Tail 30 } }
    Remove-Item $work -Recurse -Force -ErrorAction SilentlyContinue
}
if ($problems) { throw "$($problems.Count) problems: $($problems -join '; ')" }
