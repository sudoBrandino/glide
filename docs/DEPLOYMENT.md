# Deploying Glide in an organization

This guide is for IT administrators who roll Glide out to managed Macs and PCs and connect it to
the organization's **Glide Cloud** tenant: single sign-on, central policies, relayed sessions
without open ports, and an audit log. How managed mode works is specified in
[ENTERPRISE.md](ENTERPRISE.md); what it protects in [THREAT_MODEL.md](THREAT_MODEL.md#managed-mode-glide-cloud).
For a single personal install, see [INSTALL.md](INSTALL.md) instead.

> [!IMPORTANT]
> **Glide Cloud is still being built.** Enrollment, the device heartbeat and audit events work today. Sign-in, relayed
> sessions and the admin console aren't finished, so don't roll out anything that needs them yet. What this guide says
> about them is how they are planned. The installers, updating, and the policies that need no Glide Cloud
> (such as `AllowControl`) work without it: leave out the Cloud URL and the enrollment token.

## Contents

1. [What you deploy](#1-what-you-deploy)
2. [Prerequisites](#2-prerequisites)
3. [Macs: Jamf, Intune, Kandji](#3-macs)
4. [Windows: Intune, Group Policy, Configuration Manager](#4-windows)
5. [Network](#5-network)
6. [Verify](#6-verify)
7. [Update](#7-update)
8. [Uninstall](#8-uninstall)

## 1. What you deploy

From each [release](https://github.com/sudoBrandino/glide/releases):

| File | Installs | Signed |
|---|---|---|
| `Glide-<version>-macos-universal.pkg` | `/Applications/Glide.app` (controls other computers, and lets the Mac be controlled; also carries the `glide-host` and `glide-viewer` commands) and the LaunchAgent `/Library/LaunchAgents/dev.brandino.glide.host.plist`, which starts it in every user's session. With that agent, *Allow this computer to be controlled* is on and locked. It replaces `Glide Host.app` and `Glide Viewer.app` of releases up to 0.7 | From 1.0 on: Developer ID Installer; the app with Developer ID Application, hardened runtime; notarized and stapled. Earlier ones aren't notarized |
| `Glide-<version>-macos-universal.zip` | `Glide.app` alone, without the LaunchAgent: for Macs that only control other computers (deploy the app, e.g. as a Jamf/Intune app from the zip or DMG; the switch starts off) | as above |
| `Glide-<version>-windows-x64.msi` | `C:\Program Files\Glide\Glide.exe` (controls other computers, and lets the PC be controlled), one Start menu entry, optional firewall rules and sign-in start | Not code-signed: check it with `SHA256SUMS` and its attestation before you distribute it ([code signing policy](CODE_SIGNING.md)) |
| `SHA256SUMS` | checksums of every file | build provenance attestation: `gh attestation verify <file> --repo sudoBrandino/glide` |

And from this repository:

| Path | What |
|---|---|
| [`packaging/mdm/`](../packaging/mdm/) | macOS configuration profiles: PPPC (privacy permissions), managed preferences, managed login items; [`tools/fill-mdm-profiles.sh`](../tools/fill-mdm-profiles.sh) fills them in |
| [`packaging/windows/admx/`](../packaging/windows/admx/) | Group Policy / Intune administrative templates (`Glide.admx`, `en-US/Glide.adml`) |

A device becomes managed as soon as it finds a **Glide Cloud URL** and an **enrollment token** in
its managed configuration: it enrolls itself on start, and from then on its sessions go through
Glide Cloud. Controlling others and being controlled enroll separately, so a computer that does both is two devices.

## 2. Prerequisites

- **A Glide Cloud organization.** The operator creates it and sends a one-time setup link for its
  first owner ([ENTERPRISE.md §5.4](ENTERPRISE.md#54-org-onboarding-operator-provisioned)). In the
  admin console:
  1. **Single sign-on:** register Glide Cloud as an OIDC app in your identity provider (Microsoft
     Entra ID, Okta, Google Workspace…) with the redirect URI the console shows, and enter the
     issuer, client ID and secret. Optionally map IdP groups to console roles.
  2. **Policies:** who may reach which hosts, with which permissions, and whether the person at
     the host must approve ([ENTERPRISE.md §8](ENTERPRISE.md#8-access-policies)).
  3. **Org settings:** for example LAN mode off, so managed devices only accept Glide Cloud
     sessions.
  4. **An enrollment token** (Enrollment tokens → New), ideally with an expiry or a maximum
     number of uses and default tags. It goes into the MDM configuration; treat it as a secret.
- **The Cloud URL** of your tenant, e.g. `https://glide.example.com`.
- **Macs:** macOS 15 or later, Apple silicon or (from 1.0) Intel; enrolled in an MDM (user-approved or Automated
  Device Enrollment, which PPPC profiles require).
- **PCs:** Windows 10 or 11, x64. For the sharpest picture, viewers need a GPU with HEVC hardware
  decoding and the "HEVC Video Extensions" from the Microsoft Store (deploy them through the
  Microsoft Store app in Intune, or your usual Store channel). Without them they use H.264; up to
  version 1.0 they are required.
- **Network:** outbound HTTPS to the Cloud URL's host name ([§5](#5-network)).

## 3. Macs

Overview (the MDM-specific steps are in [packaging/mdm/README.md](../packaging/mdm/README.md)):

1. **Fill in the profiles** for your tenant from the release you deploy:

   ```sh
   tools/fill-mdm-profiles.sh --cloud-url https://glide.example.com --token "<enrollment token>" \
     --org "Example Corp" Glide-<version>-macos-universal.pkg out/
   ```

   This writes `glide-pppc.mobileconfig` with the host's real code requirement (bundle id
   `dev.brandino.glide.host` and Glide's Developer ID team), `glide-login-items.mobileconfig`,
   `glide-managed-preferences.mobileconfig` and `dev.brandino.glide.plist`. Managed preference
   keys (domain `dev.brandino.glide`): `CloudURL`, `EnrollmentToken`, `DeviceName`, `Tags`,
   `DisableLANMode`.
2. **Upload and scope the profiles** first: PPPC, managed login items, managed preferences.
3. **Deploy the pkg** on Macs that people connect *to* (it can also control other computers).
   On Macs used only to control other computers, deploy `Glide.app` from the zip instead: without the
   pkg's LaunchAgent, nobody can connect to them until a user turns the switch on.

| | Jamf Pro | Microsoft Intune | Kandji |
|---|---|---|---|
| pkg | Packages + Policy (Enrollment Complete, Recurring Check-in, once per computer) | Apps → macOS app (PKG) | Library → Custom App (installer package) |
| PPPC | Configuration Profile: upload, or PPPC payload | Devices → Configuration → Templates → Custom (upload) | Library → Privacy, or Custom Profile |
| Login items | Upload, or Managed Login Items payload (Label rule) | Custom profile (upload) | Custom Profile, or Login & Background Items |
| Settings | Application & Custom Settings (domain `dev.brandino.glide`, `$COMPUTERNAME` allowed) or upload | Templates → Preference file (domain `dev.brandino.glide`) | Custom Profile (`$DEVICE_NAME` allowed) |

What the user still does: **Screen Recording.** Apple does not let an MDM grant it; the PPPC
profile only allows a *standard* user to switch it on. At the first start, Glide opens
**Settings → This Computer**, which shows **Screen Recording → Allow…**, which opens the right page in System Settings. Until
then the Mac can enroll and be listed, but sessions show no picture. Accessibility (remote input;
System Settings of macOS 27.3 and later calls it **System & App Protection Override**) is granted by the profile.

If a logged-in user has a Glide they installed themselves, with its own login item, the pkg's preinstall makes macOS
forget that item. That takes about a minute and a half, once, and the installer isn't stuck: most of it is a wait on
purpose, until macOS has dropped the item. Without such an item, as on a first installation, it doesn't wait. Their Glide
is put aside meanwhile: if the installation was cut off then (a power cut, say), run it again. Its postinstall starts the host for whoever is logged in and removes per-user LaunchAgents left
by earlier personal installs (including the label `io.github.sudobrandino.glide.host` of releases up to 0.4.x), so
exactly one host runs. It also removes `Glide Host.app`
and `Glide Viewer.app` of releases up to 0.7 (checked by bundle id). Settings and pairings in
`~/Library/Application Support/Glide` are kept. Its log is in `/var/log/install.log`.

## 4. Windows

### 4.1 The MSI

Per-machine install to `C:\Program Files\Glide`. Properties:

| Property | Effect |
|---|---|
| `CLOUDURL=https://glide.example.com` | `HKLM\SOFTWARE\Policies\Glide\CloudURL` (REG_SZ) |
| `ENROLLMENTTOKEN=<token>` | `…\EnrollmentToken` (REG_SZ); hidden from MSI logs |
| `DEVICENAME=<name>` | `…\DeviceName` (REG_SZ); default: the computer name |
| `DISABLELANMODE=1` | `…\DisableLANMode` (REG_DWORD 1), and the firewall rules are left out |
| `ALLOWCONTROL=1` or `0` | `…\AllowControl` (REG_DWORD): **Allow this computer to be controlled** forced on or off for every user, greyed out in Glide |
| `AUTOSTART=1` | the sign-in entry (HKLM Run **Glide** = `Glide.exe --background`); **Open Glide when I sign in** starts on for users who haven't chosen |
| `HOSTAUTOSTART=1` | the same sign-in entry, and **Allow this computer to be controlled** starts on for users who haven't chosen: needed for PCs people connect *to* |
| `REVERSECONNECT=1` | also the firewall rule for reverse connect (TCP 7420, a Mac host dials this PC) |

The MSI installs `Glide.exe` (with `glide-client.exe` and `glide-host.exe`, small programs that
start it, for 0.7 scripts) and one Start menu entry, **Glide**. Without `DISABLELANMODE=1` it adds
inbound Windows Firewall rules for LAN connections, scoped to `Glide.exe`, Domain and Private
profiles: **Glide** and **Glide (Domain)** on TCP 7421 (another computer controls this PC), and with
`REVERSECONNECT=1` **Glide (reverse connect)** and **Glide (reverse connect, Domain)** on TCP 7420.
Managed sessions don't need them (they are outbound only).
Upgrading from 0.7 removes its shortcuts, sign-in entries and firewall rules
(`glide-client.exe` 7420, `glide-host.exe` 7421) with the old version. Because 0.7 always added
the 7420 rule, that upgrade adds **Glide (reverse connect)** too, unless you pass
`REVERSECONNECT=0`.

```bat
msiexec /i Glide-<version>-windows-x64.msi CLOUDURL=https://glide.example.com ENROLLMENTTOKEN=<token> HOSTAUTOSTART=1 /qn /l*v "%TEMP%\glide-msi.log"
```

Use `0` or `1` for `DISABLELANMODE`, `ALLOWCONTROL`, `AUTOSTART`, `HOSTAUTOSTART` and
`REVERSECONNECT`. Other nonempty values stop setup before it removes the previous version.
The error names the property to correct. For a silent install, look in the MSI log.

Values given at install are kept across upgrades (an upgrade without the properties keeps them)
and removed on uninstall. Values set by Group Policy or Intune (ADMX) take the same registry
places; prefer one channel per value. The MSI only carries over and removes values it wrote
itself: a value already set by policy is never adopted by an upgrade or deleted by an uninstall. Tags have no MSI property: set them by policy (§4.3) or as
the enrollment token's default tags.

Tip: machine policy is read before user policy. The enrollment values come as one set from the
first scope that has a `CloudURL`, `DisableLANMode` applies if either scope sets it, and
`AllowControl` comes from the first scope that sets it
([ENTERPRISE.md §11.2](ENTERPRISE.md#112-windows)).

USB redirection has two policies of its own (ADMX, no MSI property), both stricter-only:
`DisableUSBRedirection` (REG_DWORD 1: off, whatever the user's setting; either scope) and
`USBAllowedDevices` (REG_MULTI_SZ of `VVVV:PPPP` or `VVVV:*`: only those devices can be attached;
set in both scopes, a device must be in both; a malformed entry allows nothing)
([PROTOCOL.md §8.7](PROTOCOL.md#87-local-switches)).

#### Secure Screens policy

In 1.1.1, only the all-users Windows MSI includes the two Secure Screens services. A fresh install
leaves both disabled. The Microsoft Store edition and the ZIP used by `install.ps1` support
ordinary desktop sessions only.

Secure Screens requires a direct connection from the Glide 1.1.1 Mac app to a signed-in
Windows session. Glide Cloud, **From anywhere** and view-only sessions can't use it.
Neither `ALLOWCONTROL` nor `HOSTAUTOSTART` grants access. At the PC, a Windows administrator
approves [setup](WINDOWS_HOST.md#allow-a-mac). For each Mac, the person at the PC can allow
unlocking the current Windows session, answering administrator prompts, or both.

The machine policy `SecureScreens` (REG_DWORD under `HKLM\SOFTWARE\Policies\Glide`) controls
whether setup and use are allowed. With `CloudURL` present in that key, the default is off.
Without it, local setup is allowed by default. A value of `0` blocks access. A value of `1`
allows local setup and use by approved Macs. The 1.1.1 ADMX and MSI properties don't expose
this setting.

### 4.2 Intune

1. **App:** Apps → Windows → Add → **Line-of-business app** → upload the MSI. Command-line
   arguments: `CLOUDURL=https://glide.example.com ENROLLMENTTOKEN=<token> HOSTAUTOSTART=1`.
   Install context: *Device*. Assign as *Required*. (For more control over detection and
   updates, wrap it as a **Win32 app** with the Microsoft Win32 Content Prep Tool; install
   command as in §4.1, uninstall `msiexec /x {ProductCode} /qn`, detection rule: MSI product
   code, or the registry value `HKLM\SOFTWARE\Glide\Installer\Version`.)
2. **Settings by policy instead (or as well):** Devices → Configuration → Create → Windows 10
   and later → **Templates → Imported Administrative templates**; first import `Glide.admx` and
   `en-US/Glide.adml` under Devices → Configuration → Import ADMX. Then configure *Glide* → Glide
   Cloud URL, Enrollment token, Device name, Device tags, Turn off LAN mode, Allow this computer
   to be controlled, under Computer Configuration.
3. HEVC Video Extensions for viewers (recommended): Apps → Microsoft Store app (new).

### 4.3 Group Policy

1. Copy `Glide.admx` to the Central Store
   (`\\<domain>\SYSVOL\<domain>\Policies\PolicyDefinitions`) and `en-US\Glide.adml` to its
   `en-US` folder.
2. In a GPO: Computer Configuration → Policies → Administrative Templates → **Glide**: set
   *Glide Cloud URL*, *Enrollment token*, optionally *Device name* (rarely useful machine-wide),
   *Device tags*, *Turn off LAN mode*, *Allow this computer to be controlled* (Glide 0.8 and
   later). The same policies exist under User Configuration.
3. Software installation: Computer Configuration → Policies → Software Settings → Software
   installation → New → Package → the MSI on a share readable by computer accounts → *Assigned*.
   Assigned packages take no command-line properties: set the values with the ADMX policies
   above (recommended), or build a transform (`.mst`) with Orca that sets the properties and
   add it on the Modifications tab.

### 4.4 Configuration Manager (SCCM / MECM)

1. Software Library → Applications → Create Application → **Windows Installer (\*.msi file)**
   from a share; ConfigMgr reads the product code for detection.
2. Edit the deployment type's installation program:
   `msiexec /i "Glide-<version>-windows-x64.msi" CLOUDURL=https://glide.example.com ENROLLMENTTOKEN=<token> HOSTAUTOSTART=1 /qn`;
   install behavior *Install for system*, *Whether or not a user is logged on*.
3. For a new release, create a new application and set **supersedence** on the old one
   (*Uninstall* unchecked: the MSI's MajorUpgrade replaces it).

`install.ps1` (the personal installer) detects an MSI install and leaves it alone, so users who
run it don't end up with a second copy.

## 5. Network

Managed mode needs **outbound TCP 443 to the Cloud URL's host name, and nothing else**: the API,
the device hub (a WebSocket) and the session relay (a WebSocket) all live there. Nothing listens
for inbound connections for managed sessions, so no port forwarding, VPN or inbound firewall rule
is needed. Users signing in on a viewer also reach your identity provider in their browser, as for
any SSO app.

- **Proxies.** macOS uses the system proxy settings (including PAC and WPAD) through
  `URLSession`; Windows uses the system proxy settings through WinHTTP (automatic proxy on
  Windows 8.1 and later). The proxy must allow WebSocket upgrades (`Upgrade: websocket`, long-lived
  connections) to the Cloud URL's host; idle connections carry a ping every 30 seconds.
  Proxies that require interactive or NTLM/Kerberos authentication per app are not supported:
  exempt the host name from authentication.
- **TLS inspection.** The apps validate TLS against the operating system's trust store, so an
  inspection proxy whose root certificate is deployed to the devices works for the API. Session
  contents stay end-to-end encrypted by Glide's own Noise layer either way: inspection sees only
  opaque bytes, and a proxy can't impersonate a device. Inspection proxies often break or buffer
  WebSockets, though; if sessions fail to start or stall, **exempt the Cloud URL's host from
  inspection**.
- **Bandwidth.** A session is a video stream through the relay. With the automatic bitrate the
  encoder aims at about 0.2 bits per pixel per frame while the screen changes: roughly 25 Mbit/s
  at 1080p and 60 fps, up to about 100 Mbit/s at 4K, and far less for a still screen.
- **LAN mode** (direct connections, as in personal use) uses one port on the computer being controlled: 7420 on a Mac,
  7421 on Windows, 7422 on Linux. TCP carries everything, and UDP the picture where it gets through. A Windows PC that
  lets a Mac dial it (reverse connect) also listens on TCP 7420. Turn LAN mode off by org setting or `DisableLANMode` if
  you want every session to go through Glide Cloud's sign-in, policy and audit.

## 6. Verify

**Mac:**

```sh
sudo profiles show -type configuration | grep -A3 dev.brandino.glide
defaults read "/Library/Managed Preferences/dev.brandino.glide"
pkgutil --pkg-info dev.brandino.glide.host.pkg
launchctl print "gui/$(id -u)/dev.brandino.glide.host" | grep -E 'state|pid'
grep cloud ~/Library/Logs/glide-host.log | tail
```

The host's menu bar menu says "Managed by <organization>" once it has enrolled.

**Windows** (PowerShell):

```powershell
Get-ItemProperty HKLM:\SOFTWARE\Policies\Glide
Get-ItemProperty HKLM:\SOFTWARE\Glide\Installer
Get-NetFirewallRule -DisplayName 'Glide*' | Format-Table DisplayName, Profile, Enabled
Get-Service GlideSecure, GlideSecureBroker | Format-Table Name, StartType, Status
```

For the 1.1.1 MSI, `SecureScreens = 1` under **Installer** means the components are installed.
Expect both services to be **Disabled** and **Stopped** on a fresh install. After successful
setup, check **Settings → This computer → Administrator prompts and lock screen** in the
Windows account used for setup to see each Mac and its permissions.

**Console:** the devices appear under Devices with their platform, version and tags. Start a test
session from a viewer (sign in when it asks), and check that the audit log shows
`device.enrolled`, `user.signed_in`, `session.requested`, `session.started` and `session.ended`.

Common problems:

| Symptom | Check |
|---|---|
| Device never appears | Cloud URL reachable (`curl -I https://glide.example.com/` from the device, through the same proxy); token valid, not expired or used up; on a Mac, the host's log (`~/Library/Logs/glide-host.log`, lines with `cloud:`) |
| "host offline" | The host app runs (Mac: LaunchAgent; Windows: `HOSTAUTOSTART=1` or start it); WebSockets allowed by the proxy |
| Session starts but stays black (Mac) | Screen Recording not yet allowed by the user |
| No remote input (Mac) | PPPC profile installed and its code requirement matches the deployed app (`codesign -dr - /Applications/Glide.app`) |
| SmartScreen warning on Windows | The `.msi` and the programs in it aren't code-signed. Compare the hash with `SHA256SUMS`, or run `gh attestation verify <file> --repo sudoBrandino/glide` |
| Windows blocks the `.msi` or `Glide.exe`, with no **Run anyway** | Smart App Control (Windows 11) can do that, because they aren't code-signed. There is no exception for a single app. On PCs managed by an organization it can be off already; **Windows Security → App & browser control → Smart App Control settings** shows it |

## 7. Update

Glide doesn't update itself on a computer that was set up this way, and doesn't look for new versions there:
neither with the pkg or the MSI, nor where a Glide policy or profile is set. Somebody who controls the computer
can't update it either.

Deploy the newer pkg or MSI the same way; both upgrade in place and keep settings, enrollment and
pairings. On the Mac the pkg replaces the app and restarts the host; the Screen Recording grant
carries over because the code requirement doesn't change between releases. The Windows MSI's
fixed UpgradeCode makes every release replace the previous one (MajorUpgrade); keep the same
properties, or none (they are remembered).

On Windows, the running app waits for the MSI to commit and for host sessions, viewer
windows, file connections and pairing to finish. It starts the installed copy in the
same user's session, keeping a background app in the notification area. The MSI never
starts Glide as SYSTEM. A failed upgrade leaves the old app running. When upgrading
from a release without this handover (including 1.1.1), or if Glide was started as
administrator, quit and reopen Glide as a normal user once everyone has disconnected.
Do the same if Windows Installer rollback is disabled. Windows then skips the
[commit action](https://learn.microsoft.com/en-us/windows/win32/msi/commit-custom-actions)
that tells the running Glide the installation succeeded.

The MSI suppresses automatic restarts. If Windows Installer returns
[3010](https://learn.microsoft.com/en-us/windows/win32/msi/error-codes), the install
succeeded but Windows needs a restart to finish it. In an Intune Win32 app, map
`3010` to [Soft reboot](https://learn.microsoft.com/en-us/intune/intune-service/apps/apps-win32-add)
under **Program → Return codes**. Schedule that restart after sessions finish.

**Windows Secure Screens.** Deploy the complete newer all-users MSI over the existing install
so it can preserve access. Leave *Uninstall* unchecked for supersedence. The MSI doesn't
support repair or modification. Don't replace individual programs with files from the ZIP.
If Glide reports incompatible versions, update the Mac app as well. [Verify](#6-verify)
the services and permissions after the upgrade.

An org setting `min_app_version` in the console makes older apps refuse managed sessions with
"update required".

## 8. Uninstall

**Mac:** run, as root (an MDM script or policy):

```sh
/Applications/Glide.app/Contents/Resources/glide-uninstall --purge
```

It stops the host for every logged-in user, removes the LaunchAgents, the app (and `Glide Host.app` /
`Glide Viewer.app` of earlier releases) and the package receipts; `--purge` also removes every
user's Glide settings, keys, enrollment and log and resets the privacy grants. `--keep-viewer`
keeps `Glide.app` for controlling other computers and turns *Allow this computer to be
controlled* off. Then remove the
configuration profiles in the MDM. Revoke the devices in the console so their enrollment can't
be reused.

**Windows.** Uninstalling the MSI removes both services and revokes Secure Screens access for
every Mac. After reinstalling, [set up each Mac again](WINDOWS_HOST.md#recover-or-remove-access).

Uninstall the MSI (Intune: assign *Uninstall*; ConfigMgr: an uninstall deployment;
GPO: remove the package with *Immediately uninstall*), or by hand:

```powershell
$p = Get-ChildItem HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall |
  Get-ItemProperty | Where-Object DisplayName -eq 'Glide'
Start-Process msiexec.exe -Wait -ArgumentList "/x $($p.PSChildName) /qn"
```

Uninstalling ends connections. Before removing files, the MSI asks the installed Glide
to close in every Windows session, including on a silent uninstall as SYSTEM. It gives
the host up to 15 seconds to release input, restore the display and close files, then
ends remaining processes from that installation. Other copies stay open.

When you uninstall by hand with a Glide window open, Windows may ask you to close
Glide before the MSI can do so. Choose **Ignore** to continue, or quit Glide from
the notification area and choose **Retry**. **Cancel** at this prompt leaves Glide
running. Silent removal (`/qn`) skips the question. If removal fails after Glide
has closed, open it again locally to restore sharing and sign-in from its settings.

The MSI removes its machine-wide sign-in entry. Before closing, each running Glide
removes its user's `HKCU\Software\Microsoft\Windows\CurrentVersion\Run\Glide`
entry if it points to this installation. This also works when SYSTEM or a different
administrator uninstalls Glide. The MSI checks the account running the uninstall
even if Glide wasn't open there. Users who weren't running Glide and whose account
didn't run the uninstall may still have a matching entry. Remove it at their next
sign-in after checking the target. Entries for other copies stay in place.

Uninstalling removes the programs, shortcuts, firewall rules and the policy values the
MSI wrote (values set by Group Policy or Intune stay until the policy is removed). Each user's
`%APPDATA%\Glide` (settings, keys, enrollment) and `HKCU\Software\Glide` are left behind; delete them if needed, and revoke the
devices in the console.
