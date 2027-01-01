# Dot-sourced only for release-files.ps1 -SecureScreens. Check the compiled rows,
# including which component owns each setting. A name somewhere in the MSI isn't enough.
function Assert-MsiRows([string]$Table, [string]$Columns, [string[]]$Expected, [scriptblock]$Where = { $true }) {
    $fields = $Columns.Split(' ')
    $rows = @(Read-Rows $Table $fields | Where-Object -FilterScript $Where)
    $actual = foreach ($row in $rows) {
        $values = foreach ($field in $fields) {
            $value = [string]$row.$field
            # WiX generates short names. Only compare the long name.
            if ($field -in 'DefaultDir', 'FileName') { $value = $value.Split('|')[-1] }
            if ($value.Contains('|')) { throw "MSI: unexpected separator in $Table.$field" }
            $value
        }
        $values -join '|'
    }
    $diff = Compare-Object -CaseSensitive $Expected @($actual)
    if ($diff) { throw "MSI: unexpected or missing $Table rows ($Columns)" }
}

function Assert-ServiceRows {
    # Both services disabled (4), except when BOTH previously started automatically (2).
    Assert-MsiRows ServiceInstall 'Component_ Name ServiceType StartType StartName Arguments Dependencies Password' @(
        'SecureServicesOff|GlideSecure|16|4||--service|EventLog[~][~]|'
        'SecureServicesOff|GlideSecureBroker|16|4|NT SERVICE\GlideSecureBroker|--broker|GlideSecure[~][~]|'
        'SecureServicesOn|GlideSecure|16|2||--service|EventLog[~][~]|'
        'SecureServicesOn|GlideSecureBroker|16|2|NT SERVICE\GlideSecureBroker|--broker|GlideSecure[~][~]|'
    )
    $automatic = 'SECURE_START = "#2" AND SECURE_BROKER_START = "#2"'
    Assert-MsiRows Component 'Component Directory_ Attributes KeyPath Condition' @(
        "SecureServicesOff|SecureFolder|256|GlideSecureExeOff|NOT ($automatic)"
        "SecureServicesOn|SecureFolder|256|GlideSecureExeOn|$automatic"
    ) { $_.Component -like 'SecureServices*' }
    Assert-MsiRows AppSearch 'Property Signature_' @(
        'SECURE_START|FindSecureStart'
        'SECURE_BROKER_START|FindSecureBrokerStart'
    ) { $_.Property -like 'SECURE_*' }
    Assert-MsiRows RegLocator 'Signature_ Root Key Name Type' @(
        'FindSecureStart|2|SYSTEM\CurrentControlSet\Services\GlideSecure|Start|18'
        'FindSecureBrokerStart|2|SYSTEM\CurrentControlSet\Services\GlideSecureBroker|Start|18'
    ) { $_.Signature_ -like 'FindSecure*' }
    # 162 stops on install and uninstall and removes on uninstall. Only On starts (1).
    Assert-MsiRows ServiceControl 'Component_ Name Event Wait Arguments' @(
        'SecureServicesOff|GlideSecure|162|1|'
        'SecureServicesOff|GlideSecureBroker|162|1|'
        'SecureServicesOn|GlideSecure|162|1|'
        'SecureServicesOn|GlideSecureBroker|162|1|'
        'SecureServicesOn|GlideSecure|1|0|'
        'SecureServicesOn|GlideSecureBroker|1|0|'
    )
    # Failure flag, SID type (unrestricted SYSTEM service, restricted broker), privileges.
    Assert-MsiRows MsiServiceConfig 'Component_ Name Event ConfigType Argument' @(
        'SecureServiceRights|GlideSecure|1|4|1'
        'SecureServiceRights|GlideSecure|1|5|1'
        'SecureServiceRights|GlideSecure|1|6|SeTcbPrivilege[~]SeChangeNotifyPrivilege[~]SeAssignPrimaryTokenPrivilege[~]SeIncreaseQuotaPrivilege'
        'SecureServiceRights|GlideSecureBroker|1|4|1'
        'SecureServiceRights|GlideSecureBroker|1|5|3'
        'SecureServiceRights|GlideSecureBroker|1|6|SeChangeNotifyPrivilege'
    )
}

function Assert-TrustRows {
    Assert-MsiRows Directory 'Directory Directory_Parent DefaultDir' @(
        'SecureFolder|ProgramFiles64Folder|Glide Secure'
        'SecureData|SecureFolder|Data'
    ) { $_.Directory -like 'Secure*' }
    Assert-MsiRows CreateFolder 'Directory_ Component_' 'SecureData|SecureDataFolder'
    $broker = 'S-1-5-80-3393030058-3183954665-2114228310-3795664430-1133536673'
    Assert-MsiRows MsiLockPermissionsEx 'Table LockObject SDDLText Condition' "CreateFolder|SecureData|O:SYG:SYD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FR;;;$broker)|"

    # Never delete keys or grants during an upgrade.
    Assert-MsiRows RemoveFile 'Component_ FileName DirProperty InstallMode' 'SecureDataFolder|*|SecureDataToRemove|2'
    Assert-MsiRows CustomAction 'Action Type Source Target' 'SetSecureDataToRemove|51|SecureDataToRemove|[SecureData]' {
        $_.Source -match '^Secure' -or $_.Action -eq 'SetSecureDataToRemove'
    }
    # AppSearch reads the previous start modes before RemoveExistingProducts.
    Assert-MsiRows InstallExecuteSequence 'Action Sequence Condition' @(
        'AppSearch|50|'
        'SetSecureDataToRemove|1001|REMOVE = "ALL" AND NOT UPGRADINGPRODUCTCODE'
        'RemoveExistingProducts|1501|'
        'RemoveFiles|3500|'
        'CreateFolders|3700|'
        'InstallServices|5800|VersionNT'
        'MsiConfigureServices|5850|VersionNT>=600'
        'StartServices|5900|VersionNT'
    ) { $_.Action -in 'AppSearch', 'SetSecureDataToRemove', 'RemoveExistingProducts', 'RemoveFiles', 'CreateFolders', 'InstallServices', 'MsiConfigureServices', 'StartServices' }
    Assert-MsiRows LaunchCondition 'Condition' 'NOT Installed OR (REMOVE = "ALL" AND NOT REINSTALL AND NOT ADDLOCAL AND NOT PATCH)' {
        $_.Condition -match 'REINSTALL'
    }

    # Only the event log and its sources may write under Services.
    $log = 'SYSTEM\CurrentControlSet\Services\EventLog'
    Assert-MsiRows Registry 'Component_ Root Key Name Value' @(
        'SecureDataFolder|2|SOFTWARE\Glide\Installer|SecureScreens|#1'
        'SecureServiceRights|2|SOFTWARE\Glide\Installer|SecureServices|#1'
        'SecureNoReports|2|SOFTWARE\Microsoft\Windows\Windows Error Reporting\ExcludedApplications|glide-secure.exe|#1'
        "SecureEventLog|2|$log\Glide Secure|CustomSD|O:BAG:SYD:P(A;;0xf0007;;;SY)(A;;0x5;;;BA)"
        "SecureEventLog|2|$log\Glide Secure|MaxSize|#16777216"
        "SecureEventLog|2|$log\Glide Secure|Retention|#0"
        foreach ($source in 'Glide Secure\GlideSecure', 'Application\GlideSecureBroker') {
            "SecureEventSources|2|$log\$source|EventMessageFile|#%[SecureFolder]glide-secure.exe"
            "SecureEventSources|2|$log\$source|TypesSupported|#7"
        }
    ) { $_.Component_ -like 'Secure*' -or $_.Key -match '\\Services\\' }
}

function Assert-SecureMsi([string]$Version, [string[]]$Tables) {
    $numeric = $Version.Split('-')[0]
    Assert-MsiRows Property 'Property Value' @(
        "ProductVersion|$numeric"
        'ProductName|Glide'
        'ALLUSERS|1'
        'UpgradeCode|{B662162C-78E9-4C23-A6BC-57D227A3B362}'
    ) { $_.Property -in 'ProductVersion', 'ProductName', 'ALLUSERS', 'UpgradeCode', 'SecureFolder', 'SecureData', 'SecureDataToRemove', 'SECURE_START', 'SECURE_BROKER_START' }
    $secure = (Read-Rows Property @('Property', 'Value') | Where-Object Property -eq 'SecureCustomProperties').Value.Split(';')
    if ('SECURE_START' -cnotin $secure -or 'SECURE_BROKER_START' -cnotin $secure) { throw 'MSI: missing secure start properties' }
    Assert-MsiRows Feature 'Feature Level Attributes Feature_Parent' 'SecureScreens|1|16|' { $_.Feature -eq 'SecureScreens' }
    if ('SecureScreens' -in @(Read-Column 'Condition' 'Feature_')) { throw 'MSI: conditional SecureScreens feature' }
    Assert-MsiRows FeatureComponents 'Feature_ Component_' @(
        foreach ($component in 'ServicesOff', 'ServicesOn', 'ServiceRights', 'DataFolder', 'EventLog', 'EventSources', 'NoReports') {
            "SecureScreens|Secure$component"
        }
    ) { $_.Feature_ -eq 'SecureScreens' -or $_.Component_ -like 'Secure*' }
    Assert-MsiRows Component 'Component Directory_ Attributes Condition' @(
        'SecureDataFolder|SecureData|260|'
        'SecureServiceRights|SecureFolder|260|'
        'SecureNoReports|SecureFolder|260|'
        'SecureEventLog|SecureFolder|276|'
        'SecureEventSources|SecureFolder|260|'
    ) { $_.Component -like 'Secure*' -and $_.Component -notlike 'SecureServices*' }
    Assert-MsiRows Media 'Cabinet LastSequence' '#cab1.cab|6'
    Assert-MsiRows File 'File Component_ FileName Attributes Version' @(
        "GlideExe|App|Glide.exe|512|$numeric.0"
        "GlideClientExe|ClientForwarder|glide-client.exe|512|$numeric.0"
        "GlideHostExe|HostForwarder|glide-host.exe|512|$numeric.0"
        'NoticesTxt|Notices|THIRD_PARTY_NOTICES.txt|512|'
        "GlideSecureExeOff|SecureServicesOff|glide-secure.exe|512|$numeric.0"
        "GlideSecureExeOn|SecureServicesOn|glide-secure.exe|512|$numeric.0"
    )
    Assert-MsiRows Binary 'Name' @('Wix5FWCA_X64', 'GlideLifecycle')
    Assert-MsiRows Icon 'Name' 'GlideIcon.exe'
    if ('MsiServiceConfigFailureActions' -in $Tables -or 'LockPermissions' -in $Tables) { throw 'MSI: unexpected service or permission table' }
    Assert-ServiceRows
    Assert-TrustRows
}

# An administrative image can collapse the two service files to one path. Check the
# cabinet directly with the same 7-Zip used on the Windows runner for viewer-zip.
function Expand-SecureMsi([string]$Path, [string]$Destination) {
    $cab = Join-Path $Destination 'cab'
    & 7z x -tCompound -aou "-o$Destination" $Path cab1.cab | Out-Null
    if ($LASTEXITCODE) { throw 'MSI: cannot extract embedded cabinet' }
    & 7z x -tCab -aou "-o$cab" (Join-Path $Destination 'cab1.cab') | Out-Null
    if ($LASTEXITCODE) { throw 'MSI: cannot unpack embedded cabinet' }
    $names = @{
        GlideExe = 'Glide.exe'; GlideClientExe = 'glide-client.exe'; GlideHostExe = 'glide-host.exe'
        NoticesTxt = 'THIRD_PARTY_NOTICES.txt'; GlideSecureExeOff = 'glide-secure.exe'
    }
    $items = @(Get-ChildItem -LiteralPath $cab -Force)
    if (Compare-Object -CaseSensitive (@($names.Keys) + 'GlideSecureExeOn') $items.Name) { throw 'MSI: unexpected cabinet contents' }
    $off = Get-FileHash -LiteralPath (Join-Path $cab 'GlideSecureExeOff')
    $on = Get-FileHash -LiteralPath (Join-Path $cab 'GlideSecureExeOn')
    if ($off.Hash -ne $on.Hash) { throw 'MSI: different service programs on fresh install and upgrade' }
    foreach ($key in $names.Keys) {
        Rename-Item -LiteralPath (Join-Path $cab $key) -NewName $names[$key] -PassThru
    }
}

function Assert-ReleaseSignatures([string[]]$Files) {
    # Tag runs require a successful, scoped override from the signing job to accept
    # unsigned files. A production job must have valid signatures on every file.
    $unsigned = if ($env:GITHUB_EVENT_NAME -eq 'push' -and $env:GITHUB_REF -like 'refs/tags/v*') {
        $env:WINDOWS_SIGNING_MODE -ceq 'override'
    } else {
        $env:WINDOWS_SIGNING_MODE -cne 'production'
    }
    $publishers = foreach ($file in $Files) {
        $signature = Get-AuthenticodeSignature -LiteralPath $file
        if ($signature.Status -eq 'NotSigned' -and $unsigned) {
            'unsigned'
        } elseif ($signature.Status -eq 'Valid' -and $signature.SignerCertificate) {
            "$($signature.SignerCertificate.Issuer)|$($signature.SignerCertificate.Subject)"
        } else {
            throw "Invalid release signature on $file ($($signature.Status))"
        }
    }
    if (@($publishers | Sort-Object -Unique -CaseSensitive).Count -ne 1) { throw 'Inconsistent release signatures across ZIP, MSI and installed programs' }
}
