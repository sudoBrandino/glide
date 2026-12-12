# Runs with pwsh on any OS. No NetSecurity calls reach the machine.
$ErrorActionPreference = 'Stop'
$program = "C:\O'Brien\Glide\glide-host.exe"
$port = 7523
$expectedPort = $port
$expectedProgram = $program
$script:disabled = @()
$script:added = @()
function Get-NetFirewallApplicationFilter($PolicyStore) { $rules }
function Get-NetFirewallRule {
    param([Parameter(ValueFromPipeline)]$Rule, $PolicyStore, [switch]$TracePolicyStore)
    process { $Rule }
}
function Get-NetFirewallPortFilter {
    param([Parameter(ValueFromPipeline)]$Rule)
    process { $Rule }
}
function Get-NetConnectionProfile { [pscustomobject]@{ NetworkCategory='Private' } }
function Disable-NetFirewallRule($InputObject) { $script:disabled += $InputObject.Name }
function New-NetFirewallRule($DisplayName, $Program, $LocalPort, $Profile, $Direction, $Action, $Protocol) {
    if ($DisplayName -ne 'Glide Host' -or $Direction -ne 'Inbound' -or $Action -ne 'Allow' -or
        $Protocol -ne 'TCP' -or ($Profile -join ',') -ne 'Private,Domain' -or
        $Program -ne $expectedProgram -or $LocalPort -ne $expectedPort) { throw 'Wrong rule scope' }
    $script:added += $Program
}
function Rule($Name, $Action='Block', $Protocol='TCP', $LocalPort='Any', $Network='Private', $App=$program) {
    [pscustomobject]@{
        Name=$Name; Program=$App; Enabled='True'; Direction='Inbound'; Action=$Action
        Protocol=$Protocol; LocalPort=$LocalPort; Profile=$Network; PolicyStoreSourceType='Local'
    }
}
function Run-Step([bool]$repair) { . "$PSScriptRoot/../src/host/firewall.ps1" }
$prompt = "TCP Query User{aabb-1234}$program"
$rules = @(
    Rule $prompt
    Rule 'UDP Query User{abc}' Block UDP
    Rule 'unrelated' Block TCP 7420
    Rule 'public' Block TCP Any Public
    Rule 'another app' Block TCP Any Private 'C:\another\glide-host.exe'
    Rule 'Glide Host' Allow TCP $port
)
if ((Run-Step $false) -ne 'allow=1 block=1 public=0 custom=0') { throw 'Missed the TCP block' }
if ($disabled.Count -or $added.Count) { throw 'Read-only check made changes' }
Run-Step $true
if ($disabled.Count -ne 1 -or $disabled[0] -ne $prompt -or $added.Count) { throw 'Unexpected repair' }
$rules = @(Rule 'manual' Block TCP '7500-7600')
if ((Run-Step $false) -ne 'allow=0 block=1 public=0 custom=1') { throw 'Missed custom block' }
$refused = $false
try { Run-Step $true } catch { $refused = $true }
if (!$refused -or $disabled.Count -ne 1 -or $added.Count) { throw 'Changed custom block' }
$rules = @()
Run-Step $true
if ($added.Count -ne 1) { throw 'Missing scoped allow rule' }
'Host firewall checks passed'
