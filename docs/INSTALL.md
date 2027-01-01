# Installing Glide

Install Glide on both computers. Start with the [latest release](https://github.com/sudoBrandino/glide/releases/latest)
and follow the [quick start](../README.md#quick-start) to make your first connection.
To build from source, see [BUILDING.md](BUILDING.md) and [CONTRIBUTING.md](../CONTRIBUTING.md).

| Computer | What to install | Other packages |
|---|---|---|
| **Mac** (macOS 15+, Apple silicon or Intel) | [Universal DMG](https://getglide.dev/download/mac) | The ZIP contains the same app. The [managed installer](DEPLOYMENT.md) (`.pkg`) starts Glide for every user with remote control turned on. |
| **Windows 10/11** (x64) | [Microsoft Store](https://apps.microsoft.com/detail/9P877TKWC1LW) or [portable ZIP](https://getglide.dev/download/windows) | The all-users installer (`.msi`) is required for [Secure Screens](WINDOWS_HOST.md#secure-screens). |
| **Linux** (x64, preview) | Omarchy or Arch (`.pkg.tar.zst`), Ubuntu or Debian (`.deb`), Fedora (`.rpm`) | [Linux packages and supported desktops](LINUX_HOST.md#install) |

**Signing.** The Mac app is signed with a Developer ID and notarized by Apple. Microsoft signs the Store app.
**The Windows ZIP's executables and the MSI are unsigned.** [Verify the download](#1-verify-the-download)
before running either. See the [code signing policy](CODE_SIGNING.md).

The computers must speak the same protocol version. `glide-host --version` and `Glide.exe --version`
print both the release and protocol versions.

## Before you start

- Glide connects the two computers directly. The one being controlled listens on one port: 7420 on a Mac, 7421 on
  Windows, 7422 on Linux. That is TCP for everything, plus UDP for video (it falls back to TCP if UDP is blocked). The
  computer you sit at dials the other one. If your network only lets a Mac reach the PC you control it from (for example a
  Mac on a separate network segment), turn on reverse connect for it on the PC, and the Mac dials the PC instead.
- **Using Tailscale?** If Tailscale is installed and signed in on both machines, Glide detects it
  automatically, shows your Tailscale MagicDNS name and IP first, lists your peers in the
  computer list, and falls back to LAN when Tailscale isn't running. See
  [`TAILSCALE.md`](TAILSCALE.md).
- Any PC with Windows 10 or 11 (x64) gets a picture. Glide tries what the PC can decode and picks the
  best. (Before version 1.0, a PC needs HEVC: the first two rows.)

  | The PC has | What you get |
  |---|---|
  | A recent NVIDIA or Intel GPU and the "HEVC Video Extensions" from the Microsoft Store | Everything: `hybrid` and `sharp` mode, with text in full color (HEVC 4:4:4) |
  | Another GPU that decodes HEVC, and the HEVC Video Extensions | `fast` mode (4:2:0): colored text is a little softer |
  | A GPU, but no HEVC Video Extensions | `fast` mode with H.264, which needs more bandwidth for the same picture |
  | No GPU that decodes video, as in most virtual machines | The processor decodes H.264: at most 1920 pixels wide and 60 pictures a second, fewer if the processor is slow |

  If the extensions would make your picture sharper, **Settings → Picture and sound** says so and has a button that
  opens them in the Microsoft Store. Windows N editions also need Microsoft's Media Feature Pack
  (Windows Settings → Optional features); without it they have no video decoder at all.
- Glide also runs on Intel Macs that support macOS 15 or later. No real
  Intel Mac with a graphics encoder has been tried yet, only GitHub's virtual ones. Controlling a PC or a Mac from an Intel Mac works as from any Mac.
  When an Intel Mac is the one being controlled, two things are different:
  - `fast` mode only, so colored text is a little softer: Intel Macs have no encoder for full color (HEVC 4:4:4).
  - Fewer pictures a second, or a smaller picture, on a large display, if the Mac's encoder can't keep up. Glide
    adjusts that by itself.
  - A virtual Mac without a graphics encoder sends at most 1920 pixels across, because the processor does the work.

## Quick install

**Mac**

1. Open `Glide-<version>-macos-universal.dmg` and drag **Glide** to **Applications**.
   If you opened Glide on the disk image, choose **Move to Applications** when offered.
2. Eject the disk image and open Glide from Applications. If you're only using this Mac
   to control another computer, [pair from here](#41-pair-once).
3. Glide opens to your list of computers. To control this Mac from the PC, choose **Set Up This Mac…** or open
   **Glide → Settings… → This Computer** and turn on **Allow this computer to be controlled**. Glide then
   starts at login and keeps running in the menu bar when its windows are closed. Grant each missing permission separately.
   - **Screen Recording → Allow…**, switch on Glide, then **Restart Glide** when it offers it.
   - **Accessibility → Allow…**, switch on Glide. On macOS 27 this has another name, and more steps from 27.3 on:
     Glide shows them beside System Settings (see [2.3](#23-grant-screen-recording-and-accessibility)).
   - If Glide isn't in the list that opens, a small panel next to System Settings shows its
     icon: drag the icon into the list, then switch Glide on. (macOS 27 doesn't take a dragged app: there the panel
     shows how to add it with **+**.)
   - The same page shows this Mac's addresses for the viewer. If your network only lets the Mac
     reach the PC, enter the PC's address in **Settings → Advanced**.
   - Choose **Pair New Viewer…**, then [connect from the PC](#41-pair-once).
     Confirm on both screens only if the codes match.

**Windows**

1. Choose one edition and open Glide as your usual user.
   - **Microsoft Store:** The Store handles updates.
   - **Portable ZIP:** [Verify](#1-verify-the-download) and [extract the ZIP](#3-install-glide-on-the-pc),
     or use the PowerShell command below to install the same edition.
   - **All-users MSI:** [Verify](#1-verify-the-download) `Glide-<version>-windows-x64.msi` before
     approving administrator access. It installs two privileged services, disabled on a fresh install.
     To unlock a signed-in PC or answer administrator prompts from a Mac, pair normally first, then
     [set up Secure Screens](WINDOWS_HOST.md#secure-screens). The Store and ZIP editions lack these services.
2. Choose what you want to do on this PC.
   - **Use this PC from elsewhere.** Choose **Set up this computer** and follow [the Windows host steps](WINDOWS_HOST.md#set-up-both-directions).
   - **Control another computer from here.** Start pairing on that computer first. Choose **Add computer** here,
     select the nearby computer or type its address, then choose **Add and connect**. If it's already in the list,
     choose **Pair**. [Check the six digits](#41-pair-once). After that the button says **Connect**.

Glide stays in the notification area: its icon opens the window and lists your computers. To
have the window open when you sign in, turn on **Open Glide when I sign in** (Settings →
General). While this PC can be controlled, Glide starts at sign-in anyway, without a window
unless that switch is on. To control this PC from another computer, see
[WINDOWS_HOST.md](WINDOWS_HOST.md).

**From a terminal instead.** On a Mac, `install.sh` and `glide-setup` enable remote control.
For a viewer-only Mac, use the DMG or omit `&& glide-setup` from the Homebrew command.

```sh
curl -fsSL https://raw.githubusercontent.com/sudoBrandino/glide/main/install.sh | bash    # Mac
brew install --cask sudobrandino/glide/glide-host && glide-setup                            # Mac, Homebrew
```

```powershell
irm https://raw.githubusercontent.com/sudoBrandino/glide/main/install.ps1 | iex           # Windows
```

`install.sh` downloads the latest release, checks it against `SHA256SUMS` (and its build
provenance, when the GitHub CLI is installed and signed in), clears the app's quarantine flag (as
the Homebrew cask does; `install.ps1` likewise unblocks the files it copies), installs the app with a LaunchAgent,
replaces `Glide Host.app` of 0.7 and earlier (and retires `Glide Viewer.app`), turns on *Allow
this computer to be controlled*, walks through the permissions, the
connection (the PC's address is optional: the Mac listens either way) and pairing; `--help` lists
its options. It updates the copy that is already installed, in `/Applications` or
`~/Applications`, else installs to `~/Applications`; if that copy started at login as a login item,
the LaunchAgent takes over from it. If other computers control this Mac, run `glide-setup`
again after each Homebrew upgrade to restore hosting and start at login. `install.ps1` downloads
`Glide-<version>-windows-x64.zip`, checks it against `SHA256SUMS`, installs `Glide.exe` where an
existing Glide lives (a 0.7 viewer's folder included), saves the address of a computer to control (optional) in
Glide's settings, adds the **Glide** firewall rule (TCP 7421) and, with `-Reverse` (the Mac
connects to the PC), the **Glide (reverse connect)** rule (TCP 7420), adds the **Glide** Start
menu entry and asks whether to open Glide at sign-in. `-Uninstall` removes it again; the
script's header lists the options. Read a script before you pipe it into a shell: both are in this repository
([`install.sh`](../install.sh), [`install.ps1`](../install.ps1)). The sections below are the same
steps by hand.

## Contents

1. [Verify the download](#1-verify-the-download)
2. [Install the host on the Mac](#2-install-the-host-on-the-mac)
3. [Install Glide on the PC](#3-install-glide-on-the-pc)
4. [Pair and connect](#4-pair-and-connect)
5. [Update](#5-update)
6. [Uninstall](#6-uninstall)
7. [Troubleshooting](#7-troubleshooting)

## 1. Verify the download

Save `SHA256SUMS` from the [same release](https://github.com/sudoBrandino/glide/releases) beside the downloaded package. In that folder,
run the command for your system. Substitute your exact filename in the Windows example.

```sh
# Mac: look for OK beside the file you downloaded
shasum -a 256 -c SHA256SUMS --ignore-missing
```

```powershell
# Windows PowerShell: compare the two hashes, ignoring capitalization
$file = 'Glide-1.1.1-windows-x64.msi'
(Get-FileHash -LiteralPath $file -Algorithm SHA256).Hash
Select-String -Path .\SHA256SUMS -SimpleMatch $file
```

Stop if the filename is missing or the hashes differ. With the GitHub CLI, also check the build's
origin with `gh attestation verify <file> --repo sudoBrandino/glide`. Use the original package
before extracting it. `install.sh` runs this check when `gh` is installed and signed in.

## 2. Install the host on the Mac

### 2.1 Keep one copy of Glide

Use the [DMG instructions](#quick-install) or unzip `Glide-<version>-macos-universal.zip`
in Finder and move `Glide.app` to Applications. Open it from there. If you turned
on control in Settings, Glide already handles login. Skip to [permissions](#23-grant-screen-recording-and-accessibility).

**Wrong version opens or permissions won't stick?** Check both `/Applications` and
`~/Applications` (Finder → Go → Go to Folder…). The install script can use either. If you see
two copies, use **Get Info** in Finder to compare versions. Keep the copy your login item,
Homebrew or administrator uses and [update it in place](#5-update). Finish any sessions,
quit Glide, eject the DMG and open that copy directly in Finder. Check **Glide → About Glide**
before moving an unused manual copy to the Trash.

### 2.2 Start it at login (LaunchAgent)

Turning on control in Settings registers Glide's own login item. If you prefer a per-user
LaunchAgent instead, choose one of the following methods. It starts Glide at login and
restarts it if it exits.

**A. Run the installer with the [verified ZIP](#1-verify-the-download).** Substitute your
release number for `1.1.1` below.

```sh
curl -fsSL https://raw.githubusercontent.com/sudoBrandino/glide/main/install.sh \
  | bash -s -- --app ~/Downloads/Glide-1.1.1-macos-universal.zip
```

From a clone of the repository, `./install.sh --app …` does the same.

**B. Create the LaunchAgent by hand.** Set `APP` below to the installed copy (for example, `/Applications/Glide.app`).
This creates the same LaunchAgent as `install.sh`. The label must be the
app's bundle identifier, `dev.brandino.glide.host` (releases up to 0.4.x: `io.github.sudobrandino.glide.host`). `KeepAlive` restarts the host
whenever it exits, as long as the app is still there. The agent turns the switch on the first
time it starts Glide:

```sh
LABEL=dev.brandino.glide.host
APP="$HOME/Applications/Glide.app"
mkdir -p ~/Library/LaunchAgents ~/Library/Logs
cat > ~/Library/LaunchAgents/$LABEL.plist <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key><string>$LABEL</string>
  <key>ProgramArguments</key>
  <array><string>$APP/Contents/MacOS/Glide</string></array>
  <key>RunAtLoad</key><true/>
  <key>KeepAlive</key>
  <dict>
    <key>PathState</key>
    <dict><key>$APP/Contents/MacOS/Glide</key><true/></dict>
  </dict>
  <key>ThrottleInterval</key><integer>5</integer>
  <key>ProcessType</key><string>Interactive</string>
  <key>LimitLoadToSessionType</key><string>Aqua</string>
  <key>StandardOutPath</key><string>$HOME/Library/Logs/glide-host.log</string>
  <key>StandardErrorPath</key><string>$HOME/Library/Logs/glide-host.log</string>
</dict>
</plist>
EOF
launchctl bootstrap gui/$(id -u) ~/Library/LaunchAgents/$LABEL.plist
```

A Glide icon appears in the menu bar. The log is `~/Library/Logs/glide-host.log`; the first line
of each start names the version (`starting glide-host <version> (…), protocol v2`).

### 2.3 Grant Screen Recording and Accessibility

The host needs **Screen Recording** to capture the screen and **Accessibility** to inject the
keyboard and mouse. Both must be granted to *Glide* itself, not to Terminal.

Open **Glide → Settings → This Computer** and turn on **Allow this computer to be controlled**.
Click **Allow…** beside the missing permission. Start with **Screen Recording**, then return to
the same page for the mouse and keyboard. You can also click **Fix Permissions…** in the menu bar.

If you dismissed a prompt or macOS skips it, **Allow…** opens the corresponding page in **System Settings →
Privacy & Security**. Switch on **Glide**. If it isn't listed, drag Glide's icon from the panel beside
System Settings into the list (through macOS 26), or click **+** and choose `Glide.app` in Applications.
If you picked **Later** when macOS asked to reopen Glide, click **Restart Glide** once you can end
your sessions. When using the install script, choose **Later** and let the installer restart Glide.

If the switch is already on but access is missing, [check for another copy](#21-keep-one-copy-of-glide)
or an older signature. Select the stale Glide entry, click **−**, then **+** and choose the
installed `Glide.app` you just opened. Switch it on and restart Glide if prompted.

**On macOS 27** the page **Accessibility** has another name. In 27.0 to 27.2 it is **Device Control and Data Access**, with the
same switch. From 27.3 on it is **System & App Protection Override**, and Glide doesn't belong under **Accessibility**,
which is still there for assistive apps:

1. Click **+** below the list and choose Glide, under **Recently Requested** or with **Choose App…** in Applications.
2. Click **Override System Protections**. **Choose Apps** isn't enough: the other computer's mouse and keyboard are for
   everything on this Mac, and when you control another computer from here, ⌘Tab and the like would stay on this Mac.
   If you clicked it, Glide says so: click **Allow…** there again (or **−** below the list) and begin again.
3. Click **OK** for each of the five points (scroll down for the last ones), then **Allow System & App Protection Override**.
4. Enter your Mac password and click **Modify Settings** (or **Unlock**, as macOS sometimes calls it). If your account isn't
   an administrator's, macOS asks for the name and password of one.

If System Settings shows another page beside Glide's steps, click **Open the Right Page** in them. (With the keyboard: switch
to Glide with ⌘Tab and press Return.)

macOS lists everything an app could do with this permission. Glide uses it for the mouse and keyboard, on every version
of macOS:

- to move the mouse and pen, click and type on this Mac for the other computer; **Lock** can press this Mac's own
  shortcut for it
- to hold back most input from this Mac's own mouse and keyboard while [its screen is hidden](USER_GUIDE.md#hide-the-screen)
- to send shortcuts like ⌘Tab to the other computer while you control it in Glide's window

It doesn't read what is in other apps' windows with it. From 27.3 on Glide asks the Dock what kind of element it is, and
nothing else, to notice when only some apps were allowed.

What you
allowed before an update of macOS stays allowed. While Glide uses it, macOS shows that in the menu bar.

**Controlling another computer from this Mac.** Open **Glide → Settings → General → Keyboard permissions**
if ⌘Tab or ⌘Space stays on this Mac. Allow the mouse and keyboard permission described above, then
switch back to your session to retry. If macOS asks about **Input Monitoring** for detecting held keys,
use its own **Allow…** button there. Follow any restart prompt. Both permissions are optional for
ordinary typing in the viewer. Input Monitoring is never required to share this Mac.

To bring the host prompts back from Terminal, launch the app through Launch Services so macOS attributes the
request to Glide. Use the path to [your installed copy](#21-keep-one-copy-of-glide).

```sh
open -n -a /Applications/Glide.app --args --request-permissions
```

Don't run the binary inside the bundle from a Terminal window for this: macOS would attribute the
request to Terminal and ask you to grant Terminal access instead.

A new Screen Recording grant only takes effect after the host restarts: menu bar → **Restart
Glide** (the LaunchAgent starts it again).

### 2.4 Mac firewall

If the macOS firewall is on (System Settings → Network → Firewall), macOS asks whether *Glide*
may accept incoming connections: the host listens on port 7420 even when it also dials the
PC. Allow it if the PC should be able to connect to the Mac. Only with `"listen": false` (see
[4.2](#42-choose-who-connects)) does nothing listen on the Mac, and then no rule is needed.

## 3. Install Glide on the PC

1. Unzip `Glide-<version>-windows-x64.zip` (right-click → **Extract All…**) into a folder
   that will stay put, for example `%LOCALAPPDATA%\Glide`. Firewall rules and the sign-in entry
   are tied to the exe's path, so don't run it from the Downloads folder or from inside the zip.
2. Run `Glide.exe`. It is a single self-contained file. On its first start it adds the **Glide**
   Start menu entry for this copy; nothing else is installed. (`glide-client.exe` and
   `glide-host.exe` in the zip only start `Glide.exe`, so 0.7 shortcuts and scripts keep
   working; they will be removed in a later release.)

**Windows warnings.** SmartScreen may show **Unknown publisher** for the ZIP's programs or
the MSI. [Verify the original package](#1-verify-the-download) first, then choose **More info →
Run anyway**. If Windows 11 Smart App Control blocks it, use the [Microsoft Store](https://apps.microsoft.com/detail/9P877TKWC1LW) for ordinary
sessions. [Smart App Control has no per-app exception](https://support.microsoft.com/en-us/windows/security/threat-malware-protection/smart-app-control-frequently-asked-questions).

**Firewall.** Controlling another computer needs no inbound rule: Glide dials it. Glide listens on
TCP 7420 only for a computer with reverse connect on (**Let the other computer connect to this PC**
under **More options** in Add/Edit, off for computers you add), while Glide runs (its window or its notification-area
icon). A paired Mac that dials in opens nothing by itself: a notification says "*Studio* wants to
connect", and clicking it opens that computer's window (at most one such notification per computer
every 5 minutes). **Open without asking when it connects**, under it in Add/Edit, opens the
window without asking. Glide 0.8.1 turns reverse connect off once for saved computers with an
address, because 0.7 turned it on for every computer by default; turn it back on in Edit… where
you need it. It listens on TCP 7421 only
while **Allow this computer to be controlled** is on. This computer's **Windows Firewall** check finds the rules Glide needs, and
**Repair** adds them with one administrator prompt (it names Windows Firewall):
**Glide** (`Glide.exe`, TCP 7421) and, while reverse connect is used, **Glide (reverse connect)** (TCP 7420), on Private and Domain
networks. `install.ps1` (unless run with `-Yes`) and the MSI add the same rules. Without them,
a **Windows Security** prompt asks whether to allow Glide the moment it starts listening, also
when nothing of Glide is on screen (the host starts in the background as soon as **Allow this
computer to be controlled** is on). Allow it on **Private** networks only. Choosing **Allow**
needs administrator rights, and while the prompt is unanswered or after it is cancelled,
Windows adds Block rules for `Glide.exe` that keep other computers out: **Repair** turns
them off. For a tighter reverse-connect rule that admits only your Mac (run in an elevated
PowerShell, with your path and the Mac's address):

```powershell
New-NetFirewallRule -DisplayName "Glide (from the Mac only)" -Direction Inbound `
  -Program "$env:LOCALAPPDATA\Glide\Glide.exe" -Protocol TCP -LocalPort 7420 `
  -RemoteAddress 192.168.1.50 -Action Allow -Profile Private
```

Glide opens no console window. Its messages go to `%LOCALAPPDATA%\Glide\app.log` (the app),
`viewer.log` (connections) and `host.log` (control of this PC). Run from a Command Prompt or
PowerShell window, `Glide.exe --help` lists the options, and
[`windows/README.md`](../windows/README.md) documents the config file and all flags.

Settings are in `%APPDATA%\Glide\config.json`, which is created on first run. A session's Glide
menu → **Settings…** edits them; its **Advanced** page opens the file itself.

**Updating from 0.7.** Run `install.ps1` again, or quit the 0.7 viewer and Glide Host, replace
the files in their folder with the new zip's, and run `Glide.exe`. It keeps your settings, keys,
ports and pairings. It turns **Allow this computer to be controlled** on if Glide Host started
at sign-in or had paired Macs, and **Open Glide when I sign in** on if the viewer started at
sign-in. Then it replaces 0.7's sign-in entries ("Glide Viewer", the Glide Host Startup
shortcut) with one, **Glide**, and the Start menu's "Glide Viewer", "Glide Host" and "Glide Host
- Pair New Mac" with one **Glide** entry. **Repair** in This computer then replaces
0.7's *Glide Viewer* and *Glide Host* rules with the new ones. Until it does, 0.7's rules don't
cover `Glide.exe`: when its host starts, Windows Security may ask whether to allow Glide, and
leaves Block rules behind if nobody with administrator rights chooses **Allow** (see
**Firewall** above).

## 4. Pair and connect

### 4.1 Pair once

There are no passwords. Two computers are paired once, with a 6-digit code:

1. On the computer you want to control, open the pairing window. It stays open for 2 minutes.
   - **Mac:** **Settings → This Computer → Pair New Viewer…**, or the same in Glide's menu-bar icon. (Without a
     menu bar, for example over SSH: `~/Applications/Glide.app/Contents/MacOS/glide-host --pair`.)
   - **Windows:** **This computer → Pair a computer**.
   - **Linux:** **This computer → Pair a computer**, or `glide host pair` in a terminal.
2. On the computer you sit at, choose **Add computer**, select the other computer or enter its address, then choose
   **Add and connect**. **Add only** saves it for later. For a computer already in the list, choose **Pair** (on a Mac,
   **Connect**) or let it reconnect (see [4.2](#42-choose-who-connects)). It shows six digits.
3. **A Mac you want to control shows six digits too:** compare them, and confirm on both sides if they are the same.
   **A Windows or Linux PC asks for them:** type them there, then confirm on the computer you sit at. If they don't match, or the
   PC refuses them, cancel: something else answered.

The keys are now pinned on both sides, and later connections need no interaction. Without a
screen on the Mac, run `glide-host --pair` and then, once the PC shows the code,
`glide-host --pair-code NNNNNN`; the host checks the code itself.

### 4.2 Choose who connects

Either side can open the connection, and the protocol is the same in both directions. With
reverse connect on, both sides listen and dial at the same time, so one direction that your
network allows is enough. This section is about a Mac that is controlled from a Windows PC. Below,
`glide-host` stands for `~/Applications/Glide.app/Contents/MacOS/glide-host` (or the copy in
`/Applications`).

| | Mac (host) | PC (viewer) |
|---|---|---|
| **Listens** | On port 7420 while *Allow this computer to be controlled* is on | On port 7420 only for a computer with reverse connect on (**Let the other computer connect to this PC**, under **More options** in Add/Edit; off for computers you add, `install.ps1 -Reverse`) |
| **Dials the other** | Once it has the PC's address: **Settings → Advanced**, or `glide-host --set-connect PC-ADDRESS:7420` then menu bar → Restart Glide | The Mac you connect to in Glide's computer list, or `Glide.exe --viewer MAC-ADDRESS` |

- Usually it is enough to add the Mac on the PC. If only the Mac can reach the PC (for example a
  Mac on a restricted network segment), turn on reverse connect for it on the PC, give the Mac the
  PC's address, and allow Glide through Windows Firewall (This computer → **Repair**).
  When the Mac calls, the PC asks with a notification before it opens anything, unless **Open
  without asking when it connects** is on for that computer.
- The PC's address is saved in `~/Library/Application Support/Glide/host.json` (`"connect"`). The
  Mac tries again by itself while disconnected, after 2 seconds at first and then up to 10 seconds apart. Menu bar → **Stop Connecting to** *address* stops it
  until the next start; to stop for good, clear the address in **Settings → Advanced**.
- To keep the address but only connect when you ask, turn off **Connect out
  automatically when Glide starts** in **Settings → Advanced** (`"connectAtLaunch": false`).
  Glide then still listens, and menu bar → **Connect to** *address* (or **Connect Now** in Settings)
  dials it.
- With **Accept connections** off (`"listen": false`, needs the PC's address), nothing
  listens on the Mac: only the Mac connects. That one applies after a restart.
- A viewer that listens accepts only the first Mac that pairs with it (it pins that address), or
  the addresses in `"allowed_peers"` in `config.json`.
- The viewer keeps its window open across disconnects and reconnects on its own.

### 4.3 Using it

- **F11** or **Alt+Enter**: borderless fullscreen.
- Ctrl is sent as Cmd by default, so Ctrl+C copies on the Mac. `--no-ctrl-as-cmd` turns this off.
- The clipboard (text and images), Mac audio and files dragged onto the window work out of the
  box. Received files land in `~/Downloads/Glide` on the Mac and `Downloads\Glide` on the PC.
- To get files from the Mac into a folder of your choice, copy them in Finder and press **Ctrl+V**
  in Windows Explorer.
- **Ctrl+Alt+Shift+H** shows the stats overlay, and **Ctrl+Alt+Shift+Space** opens the Glide
  menu. The tray icon has a menu too (your computers, This computer, Quit Glide).

See the [user guide](USER_GUIDE.md) for display modes, file transfer and the other features.

### 4.4 Your Mac's displays and the virtual display

Glide never mirrors, rearranges or re-modes your Mac's screens on its own
([DISPLAY_MANAGEMENT.md](DISPLAY_MANAGEMENT.md)). What you see on the Mac itself:

- **A monitor or the built-in display is on** (lid open, or an external monitor attached):
  nothing changes on the Mac. Glide streams the display you pick in the viewer as it is, scaled
  to fit the PC's window.
- **Headless Mac, or lid closed with no monitor:** the host creates a **virtual display** with
  exactly the viewer's pixel size and refresh rate and streams it 1:1. It is the Mac's screen
  while you're connected. If you open the lid during the session, the virtual display goes away
  and Glide streams the built-in display again; close it and the virtual display comes back after
  about 2 seconds.

Display Mode **Automatic** never changes a physical display's resolution. Crisp, Retina and Smooth
switch it to suit the viewer (opt-in) and put it back when the viewer disconnects. Quitting or
restarting Glide (or turning hosting off) puts any changed mode back and removes the virtual
display. Nothing Glide changes survives logging out.

To turn it off: **Settings → Display**, or menu bar → **Virtual Display** → untick **Use a
Virtual Display Sized to the Viewer**, or in
`~/Library/Application Support/Glide/host.json`:

```json
"virtualDisplay": { "enabled": false }
```

The menu also offers **Add an extra virtual display alongside physical displays** (a virtual
display at the viewer's size beside your monitors while you're connected); the default is **Use
physical displays (virtual display only when headless)**.

The virtual display uses macOS's `CGVirtualDisplay`, an undocumented API that a macOS update may
change; if it's unavailable, Glide logs why and streams the monitor. To check it on your Mac
before connecting (creates temporary test displays for about 30 s; windows may move meanwhile):

```sh
~/Applications/Glide.app/Contents/MacOS/glide-host --virtual-display-selftest
```

Details: [VIRTUAL_DISPLAY.md](VIRTUAL_DISPLAY.md).

## 5. Update

Finish sessions and file transfers first. Update the copy you already use to keep your settings
and pairings.

- **Mac DMG or ZIP, Windows portable ZIP:** From 1.0 on, if Glide can replace its own files,
  open **Settings → General → Updates → Look now**, then choose **Update**. On Mac you can also
  use **Glide → Check for Updates…** or select the version already shown there. You can
  check once with daily checks off. Glide restarts and can roll back a failed update.
- **Microsoft Store:** Get updates through the Store.
- **Windows all-users MSI:** [Verify](#1-verify-the-download) and run the complete newer MSI
  over the existing installation. Uninstalling first removes Secure Screens grants. MSI repair
  is unsupported. Replacing individual files with the ZIP breaks Secure Screens.
- **Managed Mac PKG or Windows PC:** Your administrator [deploys the update](DEPLOYMENT.md).
- **Linux:** Rerun `install.sh` or [install the new package](LINUX_HOST.md#update).

**With Homebrew on a Mac.** In the Glide menu, choose **Update with Homebrew…**, then **Copy Command**.
Finish sessions and file transfers and quit Glide. In Terminal, run `brew upgrade --cask glide-host`.
If this Mac allows remote control, the copied command adds `&& glide-setup` to restore the login item
and restart hosting after a successful upgrade. On a viewer-only Mac, just reopen Glide.

**The other computer, from here.** If the other copy supports self-updates and the session menu
offers **Update Glide There**, choose it. Glide restarts there and reconnects. This is unavailable
during file transfers, while that computer controls another one or in a Glide Cloud session.
The other computer shows who updated it. To disable this there, turn off **Settings → This Computer →
Let paired computers update Glide here**.

**Upgrading a Mac from before 1.0?** Do it at the Mac. The signing certificate changed in 1.0,
so you'll need to [grant both permissions again](#23-grant-screen-recording-and-accessibility)
before you can control it remotely.

**Manual Mac update.** Open the new DMG while Glide is running and double-click Glide there.
Choose **Install** when offered. Or quit Glide, replace [the existing app](#21-keep-one-copy-of-glide)
with the copy from the DMG or ZIP, and open it once before restarting the Mac to register it at login.

**Manual Windows ZIP update.** Quit Glide from the tray. [Verify](#1-verify-the-download) and
extract the new ZIP into the same folder, replacing all three executables so the firewall and
sign-in paths stay valid. For 0.7, see [section 3](#3-install-glide-on-the-pc).

**Script installs.** Rerun [the same script](#quick-install) (`install.sh` or `install.ps1`).
On a Mac, `install.sh` also migrates the old `Glide Host.app` and its LaunchAgent from 0.7 or earlier.
An update restarts Glide, which ends any session it
runs: a computer controlling this one, or this one controlling another. If a session is live,
the installer says who is connected and asks before it goes on. On a Mac, files that are being
copied count as well, also without a session; a window with another computer's files that is only
open doesn't. Unattended (`install.sh --yes`, `install.ps1 -Yes`) it stops with an error instead
(exit code 1; for `install.ps1`, when it runs as a file); add `--force` (Mac) or `-Force` (PC) to
update anyway and end the session.

On Windows, `install.ps1` checks the ZIP and the versions of all three programs before closing
Glide. If the latest release has a lower version number than your copy, setup stops. Use
`-Version X.Y.Z` to choose an older release explicitly. For an offline install, use `-Zip PATH`
with a trusted, unmodified Windows release ZIP. This skips the online checksum check.

If setup cannot replace a file or the new `Glide.exe` fails its version check, the script tries
to restore the previous files. If Windows blocks a restore, the error names the recovery folder.
Keep that folder until you recover your files. Close any programs using the files and retry.
If setup reports that settings changed during installation, it kept the newer settings.

## 6. Uninstall

From the next version, Glide keeps a second private key beside each host or viewer key.
The names below use `<hash>` for the SHA-256 hash of the corresponding public X25519
key. Removing the desktop app alone leaves those keys with the settings. Purging the
settings removes them too.

**Mac.** `install.sh --uninstall` (or `glide-setup --uninstall`) does the first three lines, and
`--purge` the rest; with Homebrew, `brew uninstall --zap glide-host`. The settings folder is shared with
Glide Viewer.app: deleting it also removes the viewer's saved connections and keys (to keep them,
keep `viewer.json`, `viewer-key`, `glide-mldsa65-viewer-<hash>.key` and `cloud-viewer.json`).
The host signing key is `glide-mldsa65-host-<hash>.key`. By hand:

```sh
launchctl bootout gui/$(id -u)/dev.brandino.glide.host        # started by install.sh
launchctl bootout gui/$(id -u)/dev.brandino.glide.host.login  # started by the app's own login item
rm -f ~/Library/LaunchAgents/dev.brandino.glide.host.plist
rm -rf ~/Applications/Glide.app ~/Applications/Glide\ Host.app
# Optional: settings, keys and pairings (Glide Viewer.app's too, see above); the logs; the privacy grants
rm -rf ~/Library/Application\ Support/Glide ~/Library/Logs/glide-host.log ~/Library/Logs/glide-host.log.1
tccutil reset ScreenCapture dev.brandino.glide.host
tccutil reset Accessibility dev.brandino.glide.host
tccutil reset AccessibilityPerTarget dev.brandino.glide.host   # macOS 27.3 and later
defaults delete dev.brandino.glide.host   # says that there is nothing, on most Macs
```

(Releases up to 0.4.x used `io.github.sudobrandino.glide.host` in place of
`dev.brandino.glide.host`. A Mac installed from the `.pkg` uses
`sudo /Applications/Glide.app/Contents/Resources/glide-uninstall`: see
[DEPLOYMENT.md](DEPLOYMENT.md#8-uninstall).)

**PC.** If Glide came with the MSI (it lives in `C:\Program Files\Glide`), remove it in
**Settings → Apps → Glide**, or ask whoever deployed it. Otherwise run the installer with `-Uninstall` (add `-Purge` for the settings and the logs):
`& ([scriptblock]::Create((irm https://raw.githubusercontent.com/sudoBrandino/glide/main/install.ps1))) -Uninstall`.
By hand: in Glide turn off **Allow this computer to be controlled** (Settings → This computer) and **Open Glide
when I sign in** (Settings → General), which removes the **Glide** sign-in entry, then quit Glide (tray → **Quit
Glide**). Delete its folder (`Glide.exe`, `glide-client.exe`, `glide-host.exe`) and its Start
menu shortcut **Glide**. Optionally delete its settings and keys from `%APPDATA%\Glide`
(`config.json`, `host.json`, `blocked.json`, the `*.dpapi`, `*.dpapi.lock` or `*.key` files: saved computers,
the keys of paired computers, this PC's keys, a managed-mode enrollment), including
`glide-mldsa65-host-<hash>.dpapi` and `glide-mldsa65-viewer-<hash>.dpapi`, the registry key `HKCU\Software\Glide` (on
most PCs there is none) and its logs
(`%LOCALAPPDATA%\Glide\*.log` and `*.log.1`), and any firewall rule you added (below).

**Firewall rules.** The MSI removes its own rules. Rules that This computer's **Repair** or
`install.ps1` added stay behind: *Glide* and *Glide (reverse connect)*; Glide 0.7's were *Glide
Viewer* and *Glide Host* (plus a *(Tailscale)* variant of each). The MSI uses the same names, so
remove them by the path of the exe you deleted, in an administrator PowerShell:

```powershell
$exe = "$env:LOCALAPPDATA\Glide\Glide.exe"   # or glide-client.exe / glide-host.exe (0.7), or wherever it was
Get-NetFirewallApplicationFilter -PolicyStore PersistentStore |
  Where-Object { $_.Program -eq $exe } | Get-NetFirewallRule | Remove-NetFirewallRule
```

**Glide Viewer.app on the Mac** (the standalone viewer of releases up to 0.7; Glide.app replaces
it and installing Glide moves it to the Trash): quit it and delete `Glide Viewer.app` (from
`/Applications` or `~/Applications`). If it came from the viewer `.pkg`, also run
`sudo pkgutil --forget dev.brandino.glide.viewer.pkg`. To keep Glide for controlling other
computers but stop this Mac from being controlled, turn off **Settings → This Computer → Allow
this computer to be controlled** (or `glide-uninstall --keep-viewer` on a Mac installed from the
`.pkg`). Optionally delete, from `~/Library/Application Support/Glide`, `viewer.json`,
`viewer-key`, `glide-mldsa65-viewer-<hash>.key` and `cloud-viewer.json` (saved connections and
pinned host keys, this Mac's viewer keys, a managed-mode enrollment).

## 7. Troubleshooting

Look at the logs first: on the Mac, menu bar → **Open Log** (`~/Library/Logs/glide-host.log`; the
host rotates it at 10 MiB and keeps the previous one as `glide-host.log.1`); on the PC,
`%LOCALAPPDATA%\Glide\app.log`, `viewer.log` (connections) and `host.log` (control of this PC).

To follow one window across retries, search for its `viewer` label. Attempt lines show elapsed
time and when Glide will retry. The label is local to the viewer. Match it to the other
computer's host log by time. If a session opened but the picture stayed blank, look for
`frames received` and `shown` in the session total. Zero received means no video reached
the viewer. Frames received with zero shown point to the viewer's decode or display path.
Review logs before sharing them. They can include computer names and network addresses.

| Symptom | What to do |
|---|---|
| macOS says Glide is damaged or can't be opened | Stop and [verify the download](#1-verify-the-download). Get a fresh copy from the latest release. See [Apple's guidance](https://support.apple.com/en-us/102445) if the warning persists. |
| The wrong Mac version starts or permissions keep returning | [Check both Applications folders](#21-keep-one-copy-of-glide), then [remove stale permission entries](#23-grant-screen-recording-and-accessibility). |
| No nearby computer appears | Reopen [pairing](#41-pair-once) and type the address shown under **This computer**. On Mac, check **System Settings → Privacy & Security → Local Network → Glide**. |
| Glide isn't running after a restart | Open Glide. If you had replaced the app by hand and restarted before opening it, that was the reason ([Update](#5-update)). An installer of 0.5.0 to 0.9.6 may have turned off its entry in macOS's login items: then install a newer version with the current `install.sh`; with Homebrew, `brew upgrade` to 0.9.7 or later and then run `glide-setup`. If Glide is turned off in System Settings → General → Login Items, turn it on there |
| No menu-bar icon | Check that the login item is loaded: `launchctl print gui/$(id -u)/dev.brandino.glide.host`, or `….glide.host.login` if you turned it on in the app. Read the log for errors |
| Black screen, or "Screen recording NOT granted" in the log | Grant Screen Recording ([2.3](#23-grant-screen-recording-and-accessibility)), then **Restart Glide**. After an update, remove and re-add the grant |
| The picture works but the mouse and keyboard don't | Grant Accessibility to *Glide* ([2.3](#23-grant-screen-recording-and-accessibility)) |
| "capture unavailable" in the log | The display is asleep, locked or being reconfigured. The host wakes it and retries every 2 s |
| Viewer: "Not paired" or "doesn't recognize this PC" | Open the pairing window on the other computer ([4.1](#41-pair-once)). The viewer keeps retrying |
| Viewer: "HOST KEY CHANGED" | The other computer showed a different key from the one you paired. If you reset or reinstalled Glide there, select it in Glide's computer list, choose **Unpair…** and pair again. Otherwise, treat it as an impersonation attempt |
| A message about protocol v1, or "unsupported protocol version" | The other side runs an older build. Install the same release on both |
| The viewer waits forever ("Waiting for host on port 7420…") | It has no Mac address, so it only listens. Edit the computer in Glide and enter the Mac's address, or give the Mac the PC's address (its setup window, or `--set-connect`) and check This computer's firewall check |
| Can't connect to the Mac | Check the address and that port 7420 is reachable (`Test-NetConnection MAC-ADDRESS -Port 7420` in PowerShell), and the macOS firewall ([2.4](#24-mac-firewall)) |
| No hybrid or sharp mode | See **Settings → Picture and sound**: if the HEVC Video Extensions are missing, there is a button to get them. Otherwise the GPU can't decode full color. `Glide.exe --viewer --probe` prints what the PC can decode |
| No picture at all | Update Glide on the PC: before version 1.0 it needs the HEVC Video Extensions. On a Windows N edition, install the Media Feature Pack |
| Blurry picture | See *Blurry picture* in the user guide's [Troubleshooting](USER_GUIDE.md#troubleshooting) section |

When you report a bug, include `glide-host --version`, `Glide.exe --version`, the Mac and
GPU models, and the relevant log lines. Report security problems privately, as described in
[SECURITY.md](../SECURITY.md).
