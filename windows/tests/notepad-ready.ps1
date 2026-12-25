# For a throwaway Windows 11 machine of GitHub's: ends what covers its desktop after the first sign-in (questions about
# privacy, the open Start menu, an advertisement for WSL), so that a window there can get the keyboard.
$k = 'HKLM:\SOFTWARE\Policies\Microsoft\Windows\OOBE'
New-Item -Force $k | Out-Null
New-ItemProperty -Force $k DisablePrivacyExperience -Value 1 -PropertyType DWord | Out-Null
for ($i = 0; $i -lt 20; $i++) {
  Get-Process WWAHost, UserOOBEBroker, wsl, WindowsTerminal, StartMenuExperienceHost -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue
  Start-Sleep 1
}
Get-AppxPackage Microsoft.WindowsNotepad | ForEach-Object { "Notepad $($_.Version)" }
exit 0
