# Using a Windows PC from another computer

A Windows PC that runs Glide can be used from a Mac, another Windows PC or a Linux PC. This page describes the PC being
used, its **host** (the host agent inside `Glide.exe`, Rust, in `windows/`), and the viewer on a **Mac** (the Glide
app, or `glide-viewer` in Terminal; Swift, in `mac/`). The viewers on Windows and Linux have their own pages:
[the Windows viewer](USER_GUIDE.md#the-windows-viewer) and [Linux](LINUX_HOST.md#control-another-computer). So far this
has been tried with one Mac and one PC, not yet with two PCs.

[`PROTOCOL.md`](PROTOCOL.md) defines its roles as *host* (the
machine being controlled) and *viewer* (the machine in front of you). Those roles were written with
a Mac host and a Windows viewer in mind, but nothing on the wire depends on the platform. The Windows host is a Noise **responder** like the
Mac host, and the Mac viewer is a Noise **initiator** like the Windows viewer.

## Set up both directions

1. On Windows, open **Glide** (Start menu) and click **Set up this computer** or **This computer**, or
   choose **This computer…** from the Glide icon in the notification area. Turn on **Allow
   this computer to be controlled**. Glide starts its host agent, shows where it listens
   (with this PC's Tailscale name first, if it has one), and starts Glide at sign-in for as
   long as the switch is on. The switch is off on a new install.
2. The page checks Windows Firewall. If it offers **Repair**, review the program
   and port before approving the Windows administrator prompt. **Check again** refreshes
   the result. Glide and its host agent keep running as your usual user.
3. Click **Pair a computer** on the PC (This computer, or the tray menu). The other computer has 2 minutes to connect.
4. On the other computer, choose **Add computer**, select the PC or type its address, then choose **Add and connect**.
   For a PC already in your list, choose **Connect** on Mac or **Pair** on Windows and Linux.
   It shows six digits. Type them on the PC, and confirm on the other computer. If the
   PC refuses them, cancel. Paired computers are listed under This computer, with **Unpair**.

If they don't reach each other, **More → Test Connection** in the Mac's list tries the PC's TCP port without starting a session.
A reply only establishes TCP reachability.

The firewall check looks at enabled inbound rules for `Glide.exe` and its port (TCP 7421, and
7420 too when one of your saved computers uses reverse connect). Repair can disable a local TCP
block created by the Windows Firewall prompt and add the **Glide** allow rule for that port on
Private and Domain networks; it also removes Glide 0.7's rules for `glide-client.exe` and
`glide-host.exe` in Glide's folder. Public rules, UDP, custom blocks and organization policy
are left alone. The check and the repair use the Windows Firewall API directly (no
PowerShell); the repair is one administrator prompt, which names Windows Firewall, not Glide, and
`Glide.exe --host-agent --firewall-status` prints the same check from a terminal. Review the
rest separately if a connection still fails. An MSI installation already has the rule.
Without one, Windows Security asks whether to allow Glide as soon as the host agent starts
listening, although the agent has no window. **Allow** there needs administrator rights; while
the prompt is open, or once it is cancelled, Windows adds Block rules for `Glide.exe`, and the
check reports them until **Repair** turns them off. For
managed installations, ask the administrator about firewall and sign-in changes: the
`AllowControl` policy can turn the switch on or off for you and grey it out.

These settings are separate from controlling other computers from this PC. Each direction
has its own pairing.

## Starting at sign-in and recovering from a failure

Glide runs the host in your Windows session. After a reboot, sign in to Windows before
connecting. **Open Glide when I sign in** controls whether the window opens. You can leave
it off and still host in the background. **Quit Glide** stops hosting until you open Glide
again or sign in again.

Glide retries if the agent crashes. If an agent it started hasn't reported its status
after a minute, Glide also tries to restart it. Check **Settings → This computer** for the reason and the next retry.
If Windows policy blocks hosting, Glide is running as administrator, or the host settings
or key can't be read, fix that problem first. Reopen Glide as your usual user to try again.
For details, see `app.log` and `host.log` in `%LOCALAPPDATA%\Glide`.

## Status

Newer than using a Mac from a PC. Built and tested in CI. With 0.9.7, picture, sound, switching monitors, full screen, clipboard and
files were also checked in live sessions between one Mac and one PC, but not administrator prompts or the
lock screen.

| Feature | Windows host | Mac viewer |
|---|---|---|
| Noise XX handshake, key pinning, pairing with a 6-digit code confirmed on both screens | yes | yes |
| Video: hardware H.264 / HEVC 4:2:0 ("fast" mode) | yes (Media Foundation) | yes (VideoToolbox) |
| `ViewSize`: host scales capture to the viewer's display | yes | yes |
| Keyboard (USB HID usages), mouse, wheel | yes (SendInput) | yes |
| Cursor shape and position | yes | yes |
| Ping / Pong | yes | yes |
| `SetMode` bitrate and frame-rate limits, `RequestKeyframe` (refresh the picture) | yes | yes |
| Video over UDP on direct connections (§9), TCP as the fallback; from 1.0 on | yes | yes |
| Choosing the display to stream (§3.5) | yes | yes |
| A screen that fits the viewer (§3.3), from 1.0 on | yes | yes |
| Input extensions (§3.6): relative mouse, lock keys, media keys, scroll source | yes | yes |
| Touch and pen (§3.10), from 1.0 on | yes (Windows 10 1809 and later) | pen only: a Mac has no touchscreen |
| Game controllers (§11), from 1.0 on | yes, if ViGEmBus is installed | yes |
| Sound (§3.2): PCM, or Opus on slow or distant connections | yes (WASAPI) | yes |
| Microphone of the viewer (§14) | no: needs a [driver](design/MICROPHONE.md) | yes, with a Linux computer |
| Clipboard (§5): text and images, both ways | yes | yes |
| File transfer (§6), both ways | yes | yes |
| Files copied on the PC, pasted on the viewer (§6.7) | yes | yes |
| Files copied on the viewer, pasted on the PC (§6.8) | yes | yes |
| Hybrid and sharp mode ([§3.1](PROTOCOL.md)): full-color sharp text | on NVIDIA cards that encode HEVC 4:4:4, with driver 531 or newer; otherwise fast mode | hybrid mode, where the Mac decodes HEVC 4:4:4 in hardware |
| Power commands, waking the PC and hiding its screen (§12) | yes | yes |
| Dial-out from the host (§0) | not yet: the host only listens | not yet: the viewer only dials |

Capabilities the programs don't implement are simply not advertised (`codec_caps` bits, `InputCaps`,
`ClipboardCaps`, `FileCaps`), so the existing negotiation keeps each side from sending what the
other can't handle.

## A screen that fits yours

When you connect to a PC, Glide gives its monitor the resolution and text size that suit your screen best, and
puts everything back when you leave. There is nothing to set. It needs this version of Glide on both
computers.

- **It only switches if that is clearly better,** for example 1920×1080 on a 4K monitor when you sit at a
  1920×1080 laptop. The text size changes only if text would be much too small or too large for you. The
  refresh rate stays if the monitor can do it at that resolution.
- **It leaves the monitor alone** while somebody uses the PC, while a full-screen game or a presentation runs,
  and when you may only watch. During a session it doesn't switch again by itself, unless you change to another
  of the PC's displays.
- **Afterwards** resolution, text size, HDR, the arrangement of the monitors and the places of windows are as
  before. That happens 10 seconds after you left, so a short interruption changes nothing, or when a game has
  ended. If Glide or the PC crashed, it happens at the next start. What somebody changed at the PC in the
  meantime stays.
- **To choose yourself,** open **Controls → Display Mode** on the Mac, or **Display mode** in the menu of the
  Windows and Linux viewers: text at 100, 150 or 200 % (or the closest the PC's monitor can do), or *Don't
  change it*. The choice holds for the session.
- **To turn it off on the PC,** set `"display": {"mode": "manual"}` in `%APPDATA%\Glide\host.json` and restart
  Glide there. The menu still works then.
- **If a monitor shows no picture** after a switch, it gets its own resolution back after 6 seconds, and
  Glide doesn't switch it by itself any more.

**A PC without a monitor** has no picture to show: Windows only makes a desktop on something that looks like a
monitor. A dummy plug for HDMI or DisplayPort helps (about 10 USD), and Glide fits it like any other monitor.
Glide brings no display driver of its own; [why, and what there is](design/FITTED_SCREEN.md#a-pc-without-a-monitor-the-driver).

## Secure Screens

With Glide 1.1.1 on both computers, you can let a paired Mac unlock your Windows session,
answer administrator prompts, or both. **Both permissions are off by default.** You still
need your Windows password or PIN to unlock. After a restart or sign-out, sign in at the PC first.

Use the **Mac app** in a direct session with control enabled. Secure Screens is unavailable
in Glide Cloud, **From anywhere** and Remote Desktop sessions. It doesn't give the Mac control
of another user's desktop or of elevated apps on the ordinary desktop.

| Windows edition | Secure Screens in 1.1.1 |
|---|---|
| All-users MSI | Includes the two Windows services, initially disabled. Set up each Mac at the PC. |
| Portable ZIP, including installs with `install.ps1` | Ordinary desktop only |
| Microsoft Store | Ordinary desktop only |

For a new install, get `Glide-1.1.1-windows-x64.msi` from [Releases](https://github.com/sudoBrandino/glide/releases/tag/v1.1.1),
[verify the MSI](CODE_SIGNING.md#check-a-download) and run it. If you already have the MSI,
follow the [upgrade instructions](DEPLOYMENT.md#7-update).

### Allow a Mac

**Choose a Mac you trust.** Anyone controlling it could see what appears on a protected screen
and approve changes to your PC if you grant that permission. [Pair the Mac](#set-up-both-directions)
first. Pairing alone grants neither permission.

1. At the PC, open **Glide → Settings → This computer → Administrator prompts and lock screen**.
   Choose **Set up…**. Have a Windows administrator check the request and approve it.
   Leave **Allow another computer** open.
2. Connect directly from the Mac. Choose **Controls → Administrator Prompts and Lock Screen…**.
   **Start** becomes available when the PC reports that the setup window is open.
3. Choose **Start** on the Mac. At the PC, check the Windows account shown, then choose
   **Use the lock screen**, **Answer administrator prompts**, or both. Enter the code shown
   on the Mac and choose **Continue**.
4. Press **Ctrl+Alt+Delete on the PC's own keyboard**. The comparison code must appear
   immediately beside Glide. Compare it with the code on the Mac. Choose **It's the Same Code**
   on the Mac only if both match. Choose **Doesn't Match** if a clock or the Windows menu
   appears first, the code is missing or different, or you have to press Esc to see it.
   After you answer on the Mac, press Esc at the PC to return.
5. Remember the two words Glide shows on the Mac. **Check for the lock frame and both words
   before entering a password or PIN.** A program on the PC could imitate a sign-in screen.

After a remote unlock, Glide asks Windows to lock the PC when you disconnect. If Glide
can't confirm the lock, check the PC in person. Answering an administrator prompt alone
doesn't lock the PC when you leave.

### Recover or remove access

- **Setup missing?** Check that you're running the all-users copy of Glide on the PC
  (normally in `C:\Program Files\Glide`). If Glide says your organization turned it off,
  ask your administrator about the [machine policy](DEPLOYMENT.md#secure-screens-policy).
- **Turned off until Glide is updated?** If the app is older than the services, quit and
  reopen Glide. If the warning persists or the services are older, [update with the complete MSI](DEPLOYMENT.md#7-update).
- **Protected connection missing?** Don't enter a password or PIN, even if you choose
  **Continue Without It**. Answer the prompt or unlock Windows at the PC.
- **Input missing?** Clear the field before trying again. If Glide pauses remote input,
  wait for the countdown or use the keyboard at the PC.
- **Reinstalled Glide on the PC?** Uninstalling removes all Secure Screens permissions.
  If the Mac reports that the protected part of Glide changed, confirm why at the PC first.
  Only then choose **Forget Administrator Prompts and Lock Screen…** in the PC's menu in
  the Mac's computer list and [set up the Mac again](#allow-a-mac).
- **To revoke access**, choose **Remove** beside the Mac under **Administrator prompts and
  lock screen** on the PC and confirm. Ordinary pairing stays in place. **Forget** on the
  Mac only clears its saved trust decision.

## Known limits on the Windows host

- **Without the corresponding Secure Screens permission**, a viewer cannot control Windows
  administrator prompts or sign-in screens. While the PC shows one, the computer
  that controls it says so instead of leaving a stopped picture, and sends no input
  ([PROTOCOL.md](PROTOCOL.md) §3.7; the PC and a Mac from 0.9.5, the Windows and Linux viewers from 1.0). The picture and input come back by themselves when the desktop does. Before
  Glide on the PC opens such a prompt itself (**Repair**, USB sharing) while the PC is being
  controlled, it says that someone has to be at the PC.
- **The clock of the lock screen:** Windows draws it on the normal desktop, so the stream shows it. The
  host reports it as the lock screen, shown but without input, so that nobody starts to type a
  password there: the user's programs could read its first keys. It also drops presses that arrive
  while such a screen is up, so this holds for older viewers too. A Mac with lock-screen access
  can dismiss the clock and wait for Windows to show its protected sign-in screen.
- **Screen savers** run on a desktop of their own, where Windows refuses the host's input. When a viewer that
  may control the PC uses the mouse or keyboard, the host ends the saver with a key of its own, and tries again
  if it is still there. Nothing from the viewer goes to the saver, and nothing reaches the PC until the normal
  desktop is back. If the saver asks for a password, Windows locks the PC. A saver that ignores the key stays,
  and the viewer isn't told why.
- **Administrator prompts on the normal desktop** (the secure desktop turned off in Windows) can be
  seen but not answered, and Glide doesn't point that out.
- **Elevated windows:** Windows blocks input to windows running as administrator. The host
  agent refuses to start elevated (Glide started with "Run as administrator", or a scheduled
  task with "Run with highest privileges"), because paired computers could then control administrator
  windows: it logs why and exits. `Glide.exe --host-agent --allow-elevated` accepts that. With
  UAC turned off it starts as before.
- **A hidden screen isn't hidden completely:** the Start menu, notifications, administrator prompts and the
  on-screen keyboard show above the black, because Windows draws them above every normal program. A touch screen or
  a pen can't be ignored, so using one takes the PC back, like Esc.
  [More limits](USER_GUIDE.md#hide-the-screen).
- **Several displays:** Glide shows the main one, the one you pick, or with version 1.0 on both computers
  [each in a window of its own](USER_GUIDE.md#every-display-at-once). Mirrored monitors count as one.
  If Glide can't capture a display you pick, it retries, then returns to the previous display if available.
- **Game controllers** need the ViGEmBus driver, which Glide uses if it is there but doesn't install
  ([why](design/CONTROLLERS.md#windows-vigembus-but-only-if-its-there)). Up to four, all as Xbox controllers.
- **Touch and pen,** like the mouse, don't reach the windows of programs that run as administrator.
- **A PC without a graphics card**, such as most virtual machines, can be controlled too. Windows draws in
  software there, and the processor does the scaling, the colors and the encoding: H.264 in fast mode, with fewer
  pictures a second the larger the display is and the more moves on it. This was tried at 1024x768 on a
  virtual machine with Microsoft's basic display driver.
- **Full color** needs an NVIDIA card on the display that is streamed. With AMD and Intel graphics the stream is
  4:2:0: colored text is a little soft. On a rotated display every change counts as a change of the whole
  picture, so text gets sharp only once the screen is still.
- Cursor shapes are scaled to encoded pixels, as the Mac host does.
- **HDR:** with Windows HDR on, the host captures the desktop in HDR and tone-maps it to the SDR
  stream: windows, text and other SDR content look as they do on the PC at its "SDR content
  brightness" setting; HDR video and games are mapped into SDR (highlights brighter than SDR white
  get paler rather than shifting color). The stream itself is SDR.

See [`windows/README.md`](../windows/README.md) for the host agent's flags
(`Glide.exe --host-agent …`), the tray menu and the console commands.

## Tailscale

Both the Windows host and `glide-viewer` have built-in Tailscale support (zero hard dependency):
This computer shows this PC's Tailscale MagicDNS name and IP first, and
`Glide.exe --host-agent` supports `--tailscale-status`, `--tailscale-only`, and
`--no-tailscale`, while `glide-viewer` lists
discovered Windows peers in the computer list and supports `--tailscale` / `--no-tailscale`
and connecting by short Tailscale hostname or MagicDNS name. See [`TAILSCALE.md`](TAILSCALE.md).

## Managed mode

In an organization using Glide Cloud ([`ENTERPRISE.md`](ENTERPRISE.md)), Group Policy or Intune sets
`CloudURL` and `EnrollmentToken` under `HKLM\SOFTWARE\Policies\Glide`. While **Allow this computer to be
controlled** is on (the MSI's `HOSTAUTOSTART=1` turns it on for every user, the `AllowControl` policy can
force it), Glide's host agent enrolls the PC,
stays connected to the organization's hub over HTTPS (system proxy and certificate store, through WinHTTP)
and accepts **relayed** sessions from signed-in users the organization's policies allow, without pairing
and without an open inbound port:

- With `approval: required` Glide asks "NAME (email) from your organization asks to see and control this
  PC" (Decline is the default; it declines by itself after 50 s). Otherwise it accepts unless another
  session is running.
- The viewer key the cloud grants is accepted for that one session only, and never added to the paired
  computers.
- The session's permissions apply here too: a view-only session can't send input, and clipboard and file
  data are refused in directions the session doesn't allow.
- While a managed session runs, Glide's tray menu shows who is connected and offers **End the managed
  session**.
- The organization can turn LAN mode off (the host stops listening on 7421) and local pairing off (**Pair a
  computer** is disabled). `DisableLANMode` = 1 in the policy key turns LAN mode off locally.

For every user of a PC, the MSI (`packaging/windows/wix/Glide.wxs`) and Group Policy set:

| Setting | Effect |
|---|---|
| `ALLOWCONTROL=1` / `0` (MSI), or **Allow this computer to be controlled** (ADMX, `AllowControl` REG_DWORD under `SOFTWARE\Policies\Glide`) | Forces the switch on (1) or off (0) and greys it out. Off also stops a host agent started by hand. The machine value wins over the user value |
| `HOSTAUTOSTART=1` (MSI) | The HKLM sign-in entry **Glide** (`Glide.exe --background`), and the switch starts on for every user who hasn't chosen yet |
| `AUTOSTART=1` (MSI) | The same sign-in entry, and **Open Glide when I sign in** starts on for every user who hasn't chosen yet |
| `REVERSECONNECT=1` (MSI) | Adds the **Glide (reverse connect)** firewall rule (TCP 7420) besides **Glide** (TCP 7421) |

Without any of them the switch starts off, managed or not. See
[`windows/README.md`](../windows/README.md#managed-mode-glide-cloud) for the details.

## Ports

The Windows host listens on **TCP 7421** by default, not 7420. With reverse connect on for a saved
computer, Glide's viewer side listens on 7420 for a Mac host that dials in (§0), so the two
would otherwise collide. Such a call shows a notification ("*Studio* wants to connect") and opens
the computer's window only when you click it, unless **Open without asking when it
connects** is on for it. A viewer finds the port by itself when an address has none. The firewall
rules are **Glide** (`Glide.exe`, TCP 7421) and, only while reverse connect is used, **Glide
(reverse connect)** (`Glide.exe`, TCP 7420).

With Glide 1.0 or later on both computers, the picture travels over UDP, from the PC's port 7421 to a
port the Mac picks for the session; older versions use TCP. A lost
packet then costs at most one frame instead of holding up everything behind it. No firewall rule is
needed for that on the PC: it sends first, and Windows Firewall lets the answers in. Where UDP doesn't
get through, the picture uses the TCP connection, as before; Glide tries UDP again now and then. The
connection details (⌃⌥⇧H) say which one is in use. Sessions through Glide Cloud always use TCP. To keep
everything on TCP, for example while you look for a network problem, set `"udp": {"enabled": false}` in
the PC's `host.json`, or `"udpVideo": false` in the Mac's `viewer.json`.

## Keyboard mapping

The viewer is responsible for modifier remapping (PROTOCOL.md §3). The Mac viewer sends, by
default:

| Mac key | Sent as |
|---|---|
| Command | Control |
| Control | Windows (GUI) |
| Option | Alt |

so Mac shortcuts such as ⌘C, ⌘V and ⌘Tab-like habits land on their Windows equivalents.
Turn off **Map Mac modifier keys to PC keys** in Settings (`"remapModifiers": false` in
`viewer.json`) to send keys as they are; the change applies to a running session at once.
`--no-remap` turns mapping off for one run.

## Using the Mac viewer

The Mac viewer is **Glide.app** itself: opening it shows the computer list. Since 0.8 the same
app also hosts (Settings → This Computer), and it replaces `Glide Host.app` and `Glide Viewer.app`.
In Terminal, `glide-viewer` is a link to the app's executable (Homebrew links it; also
`/Applications/Glide.app/Contents/MacOS/glide-viewer`). It hands over to a running Glide, so
sessions open as windows of the one app. `glide-viewer` with no arguments opens the computer list
and never connects on its own.
`glide-viewer NAME|HOST[:PORT]` connects straight away (`--pair`, `--no-remap`, `--fullscreen`),
and `glide-viewer --forget HOST[:PORT]` unpairs from the command line.

**The computer list** (Connection → Computers, ⌘0) lists the saved connections with their address,
pairing state ("Paired with GAMING-PC", "Not paired yet") and when each was last used, grouped by
group with favorites first. Type in the search field to filter by name, address or group. The icon shows
whether it is a Mac, a Windows PC or a Linux computer. The computer says so when you connect, so one that you
just added has a neutral icon.

| Action | How | What it does |
|---|---|---|
| Connect | Return, double-click, **Connect** | Opens a session window; several can be open at once, and connecting to a computer that already has one brings it forward |
| Add | **Add Computer…**, Connection → Add Computer… (⌘N) | Name, address, port (blank: Glide finds it), group, favorite. At the top are the computers nearby that wait to be paired; a click fills in the form. **Add and Connect** opens the session, **Add Only** saves it for later |
| Edit | **More → Edit…**, right-click | Same form. A blank name becomes the address; names are unique (case-insensitive) |
| Duplicate | **More → Duplicate**, right-click | A copy named "NAME (copy)", never used |
| Remove | **More → Remove…**, Delete key, right-click | Asks first. Also forgets the computer's pinned key and the display you last chose on it, unless another saved connection is the same computer |
| Combine | **More → Combine with “NAME”…**, right-click, if two entries are the same computer | Asks first. Keeps the other entry, and this one's address as another way to the computer |
| Unpair | **More → Unpair…**, right-click | Asks first. Forgets the computer's pinned key, for every address it was reached at, and the display you last chose on it; the next connection pairs again with a 6-digit code |

These follow the same rules as the computer list in the Windows Glide window. An address that doesn't
parse, or a connection whose `platform` this viewer doesn't know, is listed but can't be opened.

**Disconnect** (⌃⌥⇧Q, Connection → Disconnect, or closing the session window) ends the session
and shows the computer list when it was the last session, also when the session was started from the command line.
Quit with ⌘Q when no session has the keyboard.

### Session controls

Everything you can adjust during a session is in one **Controls** menu. Open it:

- in a window: with the **Controls** button at the right end of the title bar;
- in full screen: move the pointer to the middle of the screen's top edge. A bar slides in with the
  computer's name, the delay, **Controls**, and buttons for the keyboard, the stats overlay, leaving
  full screen and disconnecting. It goes away 1.5 seconds after the pointer leaves it. The Mac's own
  menu bar and Dock stay away in full screen, so they never cover the PC's;
- anywhere: with ⌃⌥⇧Space, also while the PC has the keyboard.

| Item | What it does |
|---|---|
| Display | Which of the PC's displays you see: **Automatic (Main Display)**, one of them, or all at once. Only with a PC that has several, and Glide 0.9.7 or later on it (1.0 for all at once) |
| Display Mode | How the other computer sets its own display for this session: see [A screen that fits yours](#a-screen-that-fits-yours). Only with one that can change it |
| Stream Resolution | **Match This Mac's Display** (default), or at most 2560 or 1920 pixels wide. The window keeps its size |
| Frame Rate | **Match This Mac's Display** (default), or at most 60 or 30 fps |
| Video Bitrate | [Automatic or a target per display](USER_GUIDE.md#choosing-between-responsiveness-and-detail). Automatic lets the host choose |
| Send to PC | Start menu, Task View, Switch Windows, Task Manager, Screenshot, File Explorer. Sent as Windows shortcuts whatever the modifier mapping |
| Files | Send files, get the ones copied on the PC, cancel, and show what you received. See [File transfer](#file-transfer). Not with a computer that has none, or if your organization doesn't allow it |
| Power | Lock, sleep, sign out, restart, shut down. See [the user guide](USER_GUIDE.md#wake-lock-restart-and-hide-the-screen) |
| Hide the PC's Screen | The PC's own screens go black while you use it. Requires Windows 10 version 2004 or later. [What can still show](USER_GUIDE.md#hide-the-screen) |
| Mute Sound | See [Sound](#sound). Only with a computer that sends sound |
| Use Your Microphone on … | See [Microphone](#microphone). Only with a computer that can take one: Linux, for now |
| Clipboard Sync | See [Clipboard](#clipboard). Not with a computer that has none, or if your organization doesn't allow it |
| Type the Clipboard | For fields that take no paste: see [Clipboard](#clipboard). Only with a computer that takes typed text |
| Stats Overlay | Frame rate, decode time, delay, bandwidth, picture size and codec, top left |
| Enter / Exit Full Screen, Release Keyboard | As the shortcuts below |
| Input → Relative Mouse (Games, 3D) | See [Relative mouse](#relative-mouse). Only with a PC that takes it |
| Input → Map Mac Modifier Keys to PC Keys | See [Keyboard mapping](#keyboard-mapping) |
| Administrator Prompts and Lock Screen… | [Set up Secure Screens](#secure-screens) for this Mac in a direct control session |
| Pin Connection Bar | Full screen only: the bar stays |
| Refresh Picture | Asks the PC for a whole new picture |
| Reconnect, Disconnect, Computers…, Settings… | |

The names and the order follow the Windows viewer's menu. The menu only lists what works with the
computer you're connected to: a view-only managed session has nothing about input, and *Send to PC*
needs a Windows PC. From Glide 0.9.7 on, the other computer says what it is, and the Mac remembers it for
saved computers. An older host is taken for a PC unless it was saved as a Mac or uses a Mac's port.
Glide remembers the stream resolution, frame rate and bitrate settings and applies them across sessions.

**Display:** the Mac remembers the display you picked on each computer and goes back to it the next time
you connect, unless the session is managed by Glide Cloud. If the monitor is unplugged during a session,
the picture changes to the PC's main display, and back once the monitor returns. The mouse always
works on the display you see. Two monitors of the same model are numbered, "DELL U2720Q (1)" and
"(2)"; the number belongs to the connector, not to the monitor's place on the desk. In full screen, the bar names it. Choosing a display isn't input, so
view-only sessions have it too. **Show All Displays** in the same menu opens a window for each of them
([more](USER_GUIDE.md#every-display-at-once)).

### Session shortcuts

While a session is streaming, every key goes to the PC, ⌘Q and ⌘Tab included. These shortcuts
are the exception: the viewer takes them first and never sends them, with or without the
Accessibility permission, and in full screen.

| Shortcut | What it does |
|---|---|
| ⌃⌥⇧Q | Disconnect: back to the computer list |
| ⌃⌥⇧F | Enter or leave full screen |
| ⌃⌥⇧K | Release the keyboard: keys and system shortcuts (⌘Tab, ⌘Space, ⌘Q) stay on the Mac until you click the session window, switch back to it, or press ⌃⌥⇧K again |
| ⌃⌥⇧D | Reconnect |
| ⌃⌥⇧H | Show or hide the stats overlay |
| ⌃⌥⇧R | Refresh the picture |
| ⌃⌥⇧A | Mute the PC's [sound](#sound) on this Mac, or turn it on again |
| ⌃⌥⇧→, ⌃⌥⇧← | The PC's next or previous display |
| ⌃⌥⇧G | Turn the [relative mouse](#relative-mouse) on or off |
| ⌃⌥⇧V | Get the [files](#file-transfer) copied on the PC |
| ⌃⌥⇧X | Cancel the file transfer |
| ⌃⌥⇧Space | The [Controls menu](#session-controls) at the pointer |

- They're Control + Option + Shift + key on the **physical Mac keys**, whatever the
  [modifier mapping](#keyboard-mapping). Mapped, that chord would have reached the PC as
  Windows+Alt+Shift, which Windows doesn't use; unmapped, as Ctrl+Alt+Shift, the chord the Windows
  viewer reserves for its own hotkeys. The letters follow the Windows viewer where the action is
  the same (F, K, D, H, R, A, G, Space, → and ←). ⌘⌥⇧ is not reserved: it arrives as Ctrl+Alt+Shift, which Windows
  apps use.
- The letter is the key labelled with it on your keyboard layout (on AZERTY, ⌃⌥⇧Q is the key
  marked Q), the same key the menus show. On a layout without Latin letters, the US positions apply.
- So the PC never sees part of the chord, a Control, Option or Shift press is held back until
  the next key, click or scroll, or until you let go of it; a modifier tapped on its own still
  arrives (tapping Control still opens Start). If a key is already held down, modifiers go
  straight through, and the PC then sees them before the shortcut fires.
- The Connection and View menus and Settings list them, and a hint appears for a few seconds
  when a session starts streaming. Entering full screen shows how to reach the controls.
- With VoiceOver on, ⌃⌥ is the VoiceOver modifier, so VoiceOver may take these first.

### Sound

What the PC plays, you hear on the Mac, through the output chosen there. If you plug in headphones on
either computer, the sound follows. Nothing has to be set up.

- **Mute Sound** in the Controls menu, or ⌃⌥⇧A, stops it. The PC then sends no sound at all. The Mac
  remembers that for the next session.
- The Mac's volume keys set the volume on the Mac. The PC keeps playing through its own speakers, at its
  own volume.
- The PC needs a sound output, even if nobody listens there: speakers, headphones, or a monitor with
  sound. A program that takes the output for itself ("exclusive mode") can't be heard on the Mac.
- If the PC controls the Mac at the same time as the Mac controls the PC, the PC also sends back the Mac's
  own sound, and you hear it as an echo. Mute one of the two sessions.
- To never send this PC's sound to anyone, set `"audio": {"enabled": false}` in its `host.json`.

This needs Glide 0.9.7 or later on both computers.

Glide sends the sound uncompressed on a fast local network and compresses it (Opus, 128 kbit/s) when the connection is
slow or far away. How much of it waits on the Mac follows the network, so that it neither breaks up nor lags behind the
picture. The stats overlay shows both.

### Microphone

With a Linux computer, **Use Your Microphone on the Other Computer** in the Controls menu lets programs there use the
Mac's microphone, for calls or dictation. Windows PCs and Macs [can't take one yet](design/MICROPHONE.md), so the
item isn't there.

- It is off in every new session. The first time, macOS asks whether Glide may use the microphone. If you said
  no, allow it in System Settings → Privacy & Security → Microphone.
- While it's on, a microphone stays in view in the title bar, or at the top in full screen. It is red while a program
  there listens. Click it to turn the microphone off.
- It also goes off when the Mac is locked or goes to sleep, and when somebody else logs in at its screen.
- Glide uses the microphone chosen in System Settings → Sound → Input, and opens it only while a program over there
  records.
- Use headphones. Glide doesn't remove the echo of your speakers, so the others in a call could hear themselves.

### Clipboard

Copy on one computer, paste on the other: text and images, both ways. What was on the clipboard before
you connected stays where it is, and nothing over 16 MiB is sent.

Text keeps its look: fonts, colors, tables and links, for example from a website, Word or Excel. That needs Glide 1.0 or later on both computers; otherwise plain text arrives. Pictures inside a text aren't sent, only copied by themselves.

- **Clipboard Sync** in the Controls menu turns it off, or on again, for every session. The same setting
  is in Settings → General: **Sync the clipboard with the other computer**. It works at once, on both
  computers: neither sends its clipboard any more, and pasting files that were copied on the other computer
  ends. Files you send or get yourself go on. After you turn it on again, only what you copy from then on
  is synced. If the PC has Glide 0.9.6 or older, it keeps sending until the next connection, and the Mac
  throws that away.
- What a password manager marks as private isn't sent. **Also sync passwords from password managers**
  in Settings → General changes that for this Mac. The PC has its own switch: `"clipboard":
  {"syncConcealed": true}` in its `host.json`. A password that arrives keeps its mark, so it stays out
  of the clipboard history, and when the password manager clears it, it's cleared on the other side too.
  It is also taken off the other computer's clipboard when the session ends, when you turn the sync off,
  and when Glide quits there.
- While one of the two computers is locked, or runs a screen saver that asks for a password, nothing that a
  program copies on it is sent, also not after unlocking. What you copied before stays on the other
  computer, and what is copied there still arrives.
- To keep this PC's clipboard to itself, whoever connects, set `"clipboard": {"enabled": false}` in its
  `host.json`. Files copied on it stay there too.
- macOS may ask on the Mac whether Glide may paste from other apps. If you say no, copies made on the
  PC still arrive, but nothing copied on the Mac is sent.
- In a session managed by Glide Cloud, the organization decides about each direction. Its audit log
  records the direction, the kind and the size, never the content.

This needs Glide 0.9.7 or later on both computers. For files, see the next section.

**Where pasting doesn't work,** choose **Type the Clipboard** in the Controls menu (on a PC: **Type the clipboard** in
Glide's menu). Glide types the text of this computer's clipboard on the other one. Click into the field there first.

- Any key or click stops it. So does switching to another window, and a lock screen or an administrator prompt there.
- If the text has line breaks or tabs, Glide asks first: Return can send a message or run a command.
- Up to 5000 characters, without fonts and colors. It works with clipboard sync off too, and with a password from a password manager.
- The host must support typed text. On Linux, including GNOME and KDE, only characters available in the
  host's keyboard layout can be typed.

### File transfer

Files and folders go both ways over the session's encrypted connection.

- **Mac → PC:** drag them from Finder onto the session, or choose **Files → Send Files to the PC…** in the
  Controls menu. They land in `Downloads\Glide` on the PC. Mails and attachments from Mail, and pictures from
  Photos or a web page, can be dragged in the same way.
- **Mac → PC, into any folder:** copy them in Finder (⌘C), click the session, and paste in the folder on the
  PC (⌘V or Ctrl+V in Explorer). See [Pasting Mac files on the PC](#pasting-mac-files-on-the-pc).
- **PC → Mac, into any folder:** copy them on the PC (Ctrl+C in Explorer), then paste them in Finder (⌘V), or in a
  program that takes files. See [Pasting the PC's files on the Mac](#pasting-pc-files-on-the-mac).
- **PC → Mac, into the download folder:** copy them on the PC, then press ⌃⌥⇧V in the session, or choose
  **Files → Get Files Copied on the PC**. They land in the folder chosen in Settings → Sharing,
  `~/Downloads/Glide` unless you change it. A notification shows them in Finder.
- **The PC's files in a window,** also without its screen: right-click the PC in the list and choose **Show Files**, or
  **Files → Show Files on the PC** in a session. What the PC's person sees and how to turn it off is in the
  [user guide](USER_GUIDE.md#files-window).
- The title bar and the connection bar show how far a transfer is. ⌃⌥⇧X cancels it.
- Nothing is overwritten: a second `a.txt` becomes `a (2).txt`. Every file is checked after it arrives, and
  marked as downloaded from the internet. Glide never opens received files.
- While the PC is locked, or a screen saver that asks for a password runs, the files copied there stay there
  until someone unlocks the PC: ⌃⌥⇧V gets nothing, and pasting them on a Windows PC doesn't work either. That
  also goes for a computer that was connected when they were copied. If the PC is locked while files are on their
  way, the file it is at still arrives, and the next one isn't started. The PC still takes files.
- Files copied by a program that marks them as private aren't sent, unless `"clipboard":
  {"syncConcealed": true}` is in the PC's `host.json`.
- To turn it off on the Mac: Settings → General → **Exchange files with the other computer**. On the PC, set
  `"files": {"enabled": false}` in its `host.json`; `"receive": false` only stops files sent to it.
  `"downloadDir"` there chooses another folder, and `"maxTotalBytes"` (8 GiB) and `"maxFiles"` (10,000)
  limit one transfer.
- In a session managed by Glide Cloud, the organization decides about each direction, and its audit log
  records the files that were really sent, also when a transfer was cut short. View-only sessions can't send
  files to the PC.

A Windows PC that controls this PC can also paste files copied here straight into one of its folders, as with
a Mac.

#### Pasting Mac files on the PC

- When you copy files in Finder, the PC only learns how many there are. It gets the names and the contents
  when a program there pastes them.
- The PC learns that only while the session window has the keyboard. Files you copy for something else, and
  replace before you come back to the session, are never mentioned to it. Once it has learned of a copy, it
  can get those files until you copy something else, also while another window is in front. A paste that
  has begun can finish after that.
- The session shows what is being sent, and ⌃⌥⇧X cancels it. After that the PC gets nothing more of those
  files until you copy something again.
- While the Mac is locked, the PC can't start to paste its files. A paste that runs when the Mac locks goes on
  until all its files are there.
- If the connection is lost, a paste waits for up to a minute and goes on where it was, unless the Mac is locked by
  then. If Glide isn't connected again in time, the program that pastes says that it couldn't copy the file.
- It needs clipboard sync and file exchange on both computers. In a session managed by Glide Cloud, it needs
  control, and both the clipboard and files allowed toward the PC.
- The PC's limits (`maxTotalBytes`, `maxFiles`) and the Mac's own hold for one copy. A pasted file is marked as
  downloaded from the internet, and one that changed on the Mac since you copied it isn't pasted.

This needs Glide 0.9.7 or later on both computers. Pasting Mac files on the PC needs 1.0 or later.

A Windows PC or a Linux computer that controls this PC can paste its files here in the same way, by the same
rules, with Glide 1.0 or later on it. There, Ctrl+Alt+Shift+X cancels.

<a id="pasting-pc-files-on-the-mac"></a>
#### Pasting the PC's files on the Mac

- When you copy files on the PC, the Mac only learns how many there are. It gets the names when you paste, and the
  contents while Finder copies. Finder shows how far it is; ⌃⌥⇧X in the session cancels it.
- The first time you copy files on the PC, macOS asks whether Glide may access files on a network volume. Allow it: to
  macOS, the PC's files are on one. Glide reads only its own folder there. Until you have answered, ⌘V pastes
  nothing, not even what was on the Mac's clipboard before. If you said no, turn it on for Glide in **System Settings →
  Privacy & Security → Files & Folders**, and copy again. Without it, get the files in the other way below.
- While files can be pasted, macOS has a folder of Glide's mounted that only your account can look into. Finder
  doesn't show it, and it goes when it isn't needed any more or Glide ends.
- If the PC takes longer than 5 seconds to list what you copied, Glide says so. Paste again in a moment.
- If the connection is lost, a paste waits for up to a minute and goes on where it was. If Glide isn't connected again
  by then, Finder says that it couldn't copy the file.
- If the other computer is connected but sends nothing, Glide says so after a few seconds, and the paste ends in the
  same way after a minute. On a Mac, macOS may be asking there whether Glide may read the Desktop, Documents or Downloads
  folder. Allow it there; if the paste has ended by then, paste again.
- When a paste ends early, Finder may leave the file it was copying, at its full size but not complete (small files, from
  any network volume). Glide names that file. Pasting it again replaces it.
- A pasted file is checked against what the PC read, and marked as downloaded from the internet. The limits of the Mac
  (8 GiB and 10,000 files for one copy) hold here too.
- It needs clipboard sync and file exchange on both computers. While the PC is locked, nothing copied there can be
  pasted. In a session managed by Glide Cloud, the clipboard and files must be allowed toward the viewer.

It works the same for a Linux computer, and the other way round when that computer controls the Mac. It needs Glide 1.0
or later and macOS 15 or later on the Mac. Without that permission, the files go to its download folder:
press ⌃⌥⇧V in the session, or on a PC that controls the Mac choose **Files → Send files to the Mac…** (on Linux: **Send
files copied here to the Mac**).
A paste goes on after a lost connection only with 1.0 or later on both. With 1.0.0 that is only a paste on a Mac, of files
copied on a Windows or Linux computer. For every other one both computers need a newer version; else it ends with an error.

### Relative mouse

Normally the PC's pointer goes where the Mac's pointer is. Games and 3D programs that turn the view
with the mouse need its movement instead, or the view stops at the edge of the picture. ⌃⌥⇧G switches
to that: the Mac's pointer disappears and stays in the session, and only its movement is sent. Pointer
speed is then the PC's setting, not the Mac's. ⌃⌥⇧G again, ⌃⌥⇧K or another window ends it. The Controls
menu gives the pointer back while it is open.

### Game controllers and drawing tablets

A controller connected to the Mac works in games on the PC while the session has the keyboard. The pen of a
graphics tablet arrives as a pen, with pressure and tilt.
[More about both](USER_GUIDE.md#game-controllers-touch-and-pen).

### Lock keys and media keys

- **Caps Lock** on the PC follows the Mac, also when it was switched on either of them before you
  connected or while you were in another window.
- **Keypad:** it types digits, as on the Mac: Glide turns the PC's Num Lock on when you connect.
  **Clear** switches the PC's keypad between digits and arrows until the session ends.
- When the session ends, the PC gets its own Caps Lock and Num Lock back, except for one that somebody
  switched at the PC meanwhile. If a program running as administrator is in front, that happens
  afterwards. If the PC is locked by then, Num Lock waits until it's unlocked, and so does Caps Lock if
  the password screen is already up.
- **Play/pause, next and previous** go to the PC while the session has the keyboard. This needs the
  Accessibility permission, like ⌘Tab. The volume and brightness keys stay with the Mac.

All of this needs this version of Glide on the PC. With an older one, Caps Lock and Clear are sent as
ordinary keys, and media keys stay with the Mac.

**Settings** (Glide → Settings…, ⌘,; the General tab):

- **Map Mac modifier keys to PC keys** (`remapModifiers`, on by default): see
  [Keyboard mapping](#keyboard-mapping).
- **Open sessions in full screen** (`startFullScreen`, off by default). `--fullscreen` forces it
  for one run.
- **Stream resolution** (`streamResolution`, default `display`), **Frame rate** (`maxFrameRate`, default 0)
  and **Video bitrate** (`videoBitrateMbps`, default 0 for Automatic, or 6, 20 or 60). See
  [Session controls](#session-controls). Changes apply to running sessions at once.
- **Exchange files with the other computer** (`files`, on by default): see [File transfer](#file-transfer).
  Applies from the next connection.
- **Use game controllers on the other computer** (`controllers`, on by default): see
  [Game controllers and drawing tablets](#game-controllers-and-drawing-tablets). Applies at once.
- **Prefer Tailscale when connecting** (`preferTailscale`, on by default): see
  [TAILSCALE.md](TAILSCALE.md). `--tailscale` / `--no-tailscale` override it for one run.
- **Session shortcuts:** the list above, for reference.
- **This Mac's viewer key:** the fingerprint the PC shows in its pairing dialog, with a **Copy**
  button, and a button that shows `viewer.json` in Finder.

## Files

| | Windows host | Mac viewer |
|---|---|---|
| Config | `%APPDATA%\Glide\host.json` | `~/Library/Application Support/Glide/viewer.json` |
| Identity key | `%APPDATA%\Glide\host-identity.dpapi` (DPAPI, current user) | `~/Library/Application Support/Glide/viewer-key` (64 hex chars, mode 0600) |
| Pins | `host.json` `pairedViewers` | `viewer.json` `pinnedHosts` |

## When a computer's address changes

Routers now and then give a computer a new address, and `.local` Bonjour names don't resolve across
VLANs or L3 VPNs. Every viewer (iPhone, iPad, Mac, Windows, Linux) handles both automatically for
paired computers. After a session it keeps, with the pin, the names that computer has on your
network — its own name (`studio.local`) and what your router's DNS calls its address (`studio.lan`)
— along with its last private IP. If a saved private IP stops answering, the viewer tries those
names and tries the new IP first next time. If a saved `.local` name doesn't resolve (for example over a WireGuard VPN), the viewer falls back to
the computer's unicast DNS name, its last private IP, up to four additional LAN addresses it reported, and its short
hostname (so the VPN's DNS search domain can resolve it). When a VPN tunnel is active and no direct
LAN path exists, those pinned-key fallbacks race immediately alongside `.local` instead of waiting for
mDNS to time out. Only the pinned key decides that it is the same computer; if none of them leads to
it, you see what the saved address said, as before.

The viewer learns these alternatives during a connection. A VPN still needs a route to the computer.
Glide can also try another address and port already paired with the same key. It doesn't scan the network.

### You pair two computers once

What you pair with is the computer, not its address. If you add it again under another address (its VPN address,
its name, a new address from the router), Glide knows it by its key, connects without a code and says so: "This is
Studio, already paired." Both entries stay in the list, and their menu offers to combine them. A computer
with another key still pairs with the code, and an address where another computer answers than the paired one still
gives a warning. Unpairing forgets the computer at all its addresses.

## The direct way comes first

Two computers in the same local network talk to each other directly, also if the saved address is that of a VPN or
Tailscale, and also while a VPN is on. There is nothing to set:

- In a session, the host tells the viewer the addresses of its network cards (it does that for waking, too). The viewer
  keeps them with the pin.
- When it connects, the viewer looks which of them, and of the computer's other known addresses, lie in a network
  that it is in itself right now. VPNs don't count. It tries those first, and the usual way 0.3 seconds later.
  The first one where the computer proves its pinned key is used, for the video too.
- Somewhere else, no known address fits, and Glide connects as always without waiting. If the usual way fails, it also
  tries the other addresses the computer is paired under.
- On an iPhone or iPad, a running session moves over as well when a direct way appears, for example when you come
  home. On the other systems, the next connection takes it.

It needs one session first, with a host from 1.0 on that has its power commands turned on, and an IPv4 network. A
VPN that blocks the local network, or a Wi-Fi that keeps its devices apart (many guest networks do), leaves only the usual way.

## Saved connections

`viewer.json` keeps a list of saved connections:

```json
{
  "connections": [
    {
      "id": "4F0C…",
      "name": "Gaming PC",
      "platform": "windows",
      "address": "192.168.1.20:7421",
      "group": "Home",
      "favorite": true,
      "lastConnected": "2026-11-15T22:00:00Z"
    }
  ],
  "pinnedHosts": { "192.168.1.20:7421": { "key": "…", "name": "GAMING-PC", "paired": "2026-11-15T22:00:00Z" } },
  "remapModifiers": true,
  "startFullScreen": false,
  "preferTailscale": true,
  "streamResolution": "display",
  "maxFrameRate": 0,
  "videoBitrateMbps": 0,
  "pinConnectionBar": false,
  "udpVideo": true,
  "lastDisplays": {}
}
```

`platform` names the host's OS (`"windows"` or `"mac"`); it decides under which
port the key of an address without one is kept (7421 for Windows, 7420 for a Mac). Connections added in the computer
list are `"windows"`, whatever answers there; editing one keeps its platform. `port` of an entry in `pinnedHosts` is
where the computer was found, if the address has no port. Several entries there with the same key are one computer. Older files without `startFullScreen` read as off. `address` is `HOST[:PORT]` in one string. The
fields match the saved computers in Windows Glide's `config.json` (`id`, `name`,
`platform`, `address`, `group`, `favorite`, `last_connected`), so both connection lists behave
the same way.
