# The USB launcher requires these exact MSI defaults. Read the WiX source without
# installing anything, changing the registry or starting Glide.
$ErrorActionPreference = 'Stop'
[xml]$wix = Get-Content -LiteralPath (Join-Path $PSScriptRoot '../../packaging/windows/wix/Glide.wxs') -Raw
$ns = [Xml.XmlNamespaceManager]::new($wix.NameTable)
$ns.AddNamespace('w', $wix.DocumentElement.NamespaceURI)
$package = $wix.SelectSingleNode('/w:Wix/w:Package[@Scope="perMachine"]', $ns)
if (!$package -or !$package.SelectSingleNode('w:StandardDirectory[@Id="ProgramFiles64Folder"]/w:Directory[@Id="INSTALLFOLDER" and @Name="Glide"]', $ns)) {
    throw 'USB setup expects the all-users MSI under the 64-bit Program Files folder.'
}
$core = $package.SelectSingleNode('w:Feature[@Id="Core" and @AllowAbsent="no"]', $ns)
$folder = $wix.SelectSingleNode('//w:DirectoryRef[@Id="INSTALLFOLDER"]', $ns)
if (!$core.SelectSingleNode('w:ComponentRef[@Id="App"]', $ns) -or
    !$folder.SelectSingleNode('w:Component[@Id="App"]/w:File[@Id="GlideExe" and @Source="$(var.ExeDir)\Glide.exe"]', $ns)) {
    throw 'USB setup expects Glide.exe in the core MSI installation.'
}
if (!$core.SelectSingleNode('w:ComponentRef[@Id="InstallMarker"]', $ns) -or
    !$folder.SelectSingleNode('w:Component[@Id="InstallMarker" and @Bitness="always64"]/w:RegistryValue[@Root="HKLM" and @Key="SOFTWARE\Glide\Installer" and @Name="InstallDir" and @Type="string" and @Value="[INSTALLFOLDER]"]', $ns)) {
    throw 'USB setup expects the core MSI to record InstallDir in the 64-bit machine registry.'
}
'USB setup matches the MSI program and machine installation marker.'
