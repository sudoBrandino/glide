# Embedded by the host setup dialog. The caller supplies $program, $port and $repair.
$ErrorActionPreference = 'Stop'
function Get-HostRule($store) {
    Get-NetFirewallApplicationFilter -PolicyStore $store |
        Where-Object { $_.Program -eq $program } |
        Get-NetFirewallRule -PolicyStore $store -TracePolicyStore:($store -eq "ActiveStore") |
        Where-Object { $_.Enabled -eq 'True' -and $_.Direction -eq 'Inbound' -and
            "$($_.Profile)" -match 'Any|Private|Domain' }
}
function Test-HostPort($filter) {
    if ($filter.Protocol -notin 'Any','TCP','6') { return $false }
    foreach ($p in $filter.LocalPort) {
        if ($p -eq 'Any' -or $p -eq "$port") { return $true }
        if ($p -match '^(\d+)-(\d+)$' -and [int]$Matches[1] -le $port -and [int]$Matches[2] -ge $port) { return $true }
    }
    return $false
}
$allow = 0
$block = 0
$custom = 0
foreach ($rule in (Get-HostRule ActiveStore)) {
    $filter = $rule | Get-NetFirewallPortFilter
    if (!$filter) { throw 'Missing port filter' }
    if (!(Test-HostPort $filter)) { continue }
    if ($rule.Action -eq 'Allow') {
        if ("$($rule.Profile)" -match 'Any|Private') { $allow++ }
    } elseif ($rule.Action -eq 'Block') {
        $block++
        if ($rule.Name -notmatch '^TCP Query User\{[0-9a-f-]+\}' -or
            "$($rule.Profile)" -match 'Any|Public' -or $rule.PolicyStoreSourceType -ne 'Local') { $custom++ }
    }
}
if (!$repair) {
    $public = @(Get-NetConnectionProfile | Where-Object { $_.NetworkCategory -eq 'Public' }).Count
    "allow=$allow block=$block public=$([int]($public -gt 0)) custom=$custom"
    return
}
# Re-evaluate on elevation. Never disable a custom rule, a policy rule, or a Public block.
if ($custom) { throw 'Review the blocking rule in Windows Firewall' }
if (!$allow) {
    New-NetFirewallRule -DisplayName 'Glide Host' -Direction Inbound -Action Allow -Protocol TCP `
        -Program $program -LocalPort $port -Profile Private,Domain | Out-Null
}
if ($block) {
    foreach ($rule in (Get-HostRule PersistentStore)) {
        if ($rule.Action -ne 'Block' -or $rule.Name -notmatch '^TCP Query User\{[0-9a-f-]+\}' -or
            "$($rule.Profile)" -match 'Any|Public') { continue }
        $filter = $rule | Get-NetFirewallPortFilter
        if ($filter.Protocol -in 'TCP','6' -and (Test-HostPort $filter)) {
            Disable-NetFirewallRule -InputObject $rule | Out-Null
        }
    }
}
