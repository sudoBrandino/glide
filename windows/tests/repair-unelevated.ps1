# CI: firewall Repair, and repairing the USB rule, work from a Glide that isn't elevated, through
# Windows' own elevated firewall object (win::firewall::elevated_policy, #129). Runs the ignored
# tests `*_through_the_elevated_object` as a new administrator account whose processes, as on any PC
# with UAC, start without administrator rights.
#
# For a throwaway Windows machine, run as administrator: it adds an account and sets UAC to elevate
# without asking (nobody is there to answer), so the prompt itself isn't tested.
#
#   repair-unelevated.ps1 -TestExe path\to\glide-<hash>.exe    (cargo test --lib --no-run)
param([Parameter(Mandatory)][string]$TestExe)
$ErrorActionPreference = 'Stop'
$policy = 'HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System'
if ((Get-ItemProperty $policy).EnableLUA -ne 1) { throw 'UAC is off: this would test nothing' }
Set-ItemProperty $policy ConsentPromptBehaviorAdmin 0

$dir = "$env:SystemDrive\glide-repair-test"
New-Item -ItemType Directory $dir | Out-Null
Copy-Item $TestExe "$dir\test.exe"
icacls $dir /grant 'Users:(OI)(CI)M' | Out-Null

$secret = 'Gl1de!' + [guid]::NewGuid().ToString('N')
Write-Output "::add-mask::$secret"
$secure = ConvertTo-SecureString $secret -AsPlainText -Force
New-LocalUser glidetest -Password $secure | Out-Null
Add-LocalGroupMember -Group Administrators -Member glidetest
$as = [pscredential]::new('glidetest', $secure)
$p = Start-Process "$dir\test.exe" -Credential $as -WorkingDirectory $dir -PassThru `
    -ArgumentList '--ignored', '_through_the_elevated_object', '--nocapture', '--test-threads=1' `
    -RedirectStandardOutput "$dir\out.txt" -RedirectStandardError "$dir\err.txt"
$null = $p.Handle  # keep the handle so ExitCode is available after exit
if (-not $p.WaitForExit(120000)) { $p.Kill(); throw 'the tests hung' }
Get-Content "$dir\out.txt", "$dir\err.txt"
if ($p.ExitCode -ne 0) { throw "the tests failed (exit $($p.ExitCode))" }
if (-not (Select-String -Path "$dir\out.txt" -Pattern '2 passed' -Quiet)) { throw 'the tests did not run' }
