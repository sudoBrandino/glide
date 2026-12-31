# Using Glide

The computer you control is the *host*. The device in front of you is the *viewer*. Mac, Windows and
Linux can be either. iPhone and iPad are viewers. Start with [installation](INSTALL.md) or
[building from source](BUILDING.md). For platform details, see [Windows hosts](WINDOWS_HOST.md),
[Mac viewer controls](WINDOWS_HOST.md#session-controls) and [Linux](LINUX_HOST.md) (preview).

- [Pairing and security](#security)
- [Find a computer or shortcut](#find-a-computer-or-shortcut)
- [iPhone and iPad](#iphone-and-ipad)
- [Choosing a video bitrate](#choosing-between-responsiveness-and-detail)
- [Every display at once](#every-display-at-once)
- [The Mac's menu bar, settings and display mode](#host-menu-bar-and-display-mode)
- [The Windows viewer](#the-windows-viewer)
- [Game controllers, touch and pen](#game-controllers-touch-and-pen)
- [Wake, lock, restart and hide the screen](#wake-lock-restart-and-hide-the-screen)
- [File transfer](#file-transfer), and [recovering one that stopped](FILE_TRANSFERS.md#recover-a-transfer)
- [Which side connects](#network-model)
- [Mac permissions, configuration file and flags](#mac-reference)
- [Troubleshooting](#troubleshooting), and [black bars, the wrong monitor or a changed resolution on a Mac](DISPLAY_MANAGEMENT.md)
- [Keyboard navigation, screen readers and larger text](ACCESSIBILITY.md)

New versions of Glide, on this computer and on the one you control: [Update](INSTALL.md#5-update).

## Security

Security v2 ([`PROTOCOL.md`](PROTOCOL.md) §1–2):

- **Handshake:** Noise_XX_25519_ChaChaPoly_SHA256. Each side has a long-term key, for example a Mac's in
  `~/Library/Application Support/Glide/host-key` and a Windows PC's, DPAPI-encrypted, in `identity.dpapi`.
  No password exists, so there is nothing to guess offline.
- **Pinning:** the host only accepts viewers in its paired list; the viewer only accepts the host key
  it paired with ("HOST KEY CHANGED" otherwise, and it aborts before revealing its own key).
- **Record layer:** ChaCha20-Poly1305 with the Noise transport keys and per-direction counters.
  Any failure to decrypt closes the connection.
- **Rate limiting:** failed attempts back off per address (1 s → 60 s); pre-auth records are capped.

### Pairing (once per viewer)

1. On the computer you want to control, open **Settings → This computer** and turn on **Allow this computer to be controlled**.
   Choose **Pair a computer** on Windows or Linux, or **Pair New Viewer…** on a Mac. Pairing stays open for 2 minutes.
   You can also open pairing with `glide host pair` on Linux or `glide-host --pair` on a Mac.
2. On the computer you sit at, choose **Add computer**, select the nearby computer or enter its address, then choose
   **Add and connect**. **Add only** saves it for later. For a computer already listed, choose **Pair** (**Connect** on a Mac).
   The viewer shows a 6-digit code.
   A Mac host shows the same code in an alert (or the terminal asks you to type it). A Windows or Linux host asks you to type it there.
3. Confirm on both sides only if the codes match or the host accepts the code you entered.
   Glide saves the keys so you can reconnect without a code.

Without a screen on the Mac: `glide-host --pair` (non-interactive) then, once the viewer shows the
code, `glide-host --pair-code NNNNNN` — the host checks the typed code itself.
To unpair: **Unpair…** in Glide's computer list on the viewer, and on the host under *This computer*. A Mac also has it
in the menu-bar icon → *Paired Viewers ▸ name ▸ Unpair…* (or `glide-host --unpair NAME`).

Keep Glide on a network you trust, and don't forward its port to the internet.

## Find a computer or shortcut

In **Computers**, search by name or address. On a desktop, you can also search by group.

- **Windows and Linux:** press **Ctrl+F**. Combine words in any order, even with **Favorites**
  on. For example, `work 100.64` can match a saved name and part of its Tailscale address. Press
  **Enter** to connect to a single match. If several match, select one with the arrow keys first.
  If you use groups, choose **All groups** beside the search to see only one of them.
- **Mac:** press **⌘F**. **Escape** in the field or filtered list clears the search and returns
  to the selected computer without changing **Favorites only**.
- **iPhone and iPad:** tap **Find a Computer** (magnifying glass) or press **⌘F**. Combine parts
  of the saved name and address in any order, such as `studio 192.168`. Tap the star for favorites
  only. Tap a result to connect, or press **Return** when your search has just one match.

To look up a session shortcut on Windows or Linux, open **Settings → Keyboard and mouse** and press
**Ctrl+F**. Search **Session shortcuts** by action (`stats overlay`) or keys (`shift h`). **Escape**
clears the search.

## Host menu bar and display mode

While *Allow this computer to be controlled* is on, Glide stays in the Mac menu bar even
when you close its windows. Hover over the icon to see who’s connected, who has files open,
or why Glide is waiting. Click it to manage connections.

- **Disconnect “name”** ends that viewer’s session. Each computer browsing files without
  the screen has its own disconnect command. In a managed session, the command reads **End Session**.
- **Pause Hosting** blocks new connections and stops outgoing attempts. When someone is
  connected, the command reads **Disconnect All and Pause Hosting** because it also ends
  active sessions and file transfers. **Resume Hosting** allows connections again.
- With a saved address, **Connect to** *address* starts retrying and **Stop Connecting to**
  *address* stops. While connected or paused, **Stop Auto-Connect to** *address* stops future
  attempts without ending the session. This leaves the startup preference in Settings unchanged.
- **Connection Details** shows the stream mode, resolution, frame rate, bitrate and latency.
  Permission warnings open the setup checklist. The menu also shows the last security event.

Choose **Open Glide** to bring back the computer list and Dock icon. Uncheck **Allow This
Computer to Be Controlled** to turn hosting off. **Quit Glide** stops the agent until the next login.

**Settings…** (⌘,) opens one Settings window for both roles: the viewer's organization sign-in,
key remapping, full screen, Tailscale preference, session shortcuts and the log (General); *Allow
this computer to be controlled*, its status, permissions, addresses, Tailscale, paired viewers with
Pair New Viewer… and the setup checklist (This Computer); display mode and virtual display
(Display); clipboard, audio, power commands, hiding the screen and file transfer with the received-files folder (Sharing); and the
address for reverse connect, listening, Tailscale-only, the config folder and Reset Settings,
which keeps paired viewers, this Mac's key and the switch (Advanced).
Clipboard sync has a switch for each role: the one under General counts while you control another computer from this Mac,
the one under Sharing while this Mac is controlled. To never sync, turn off both.
`glide-host --settings-preview OUT.png --tab NAME` renders a tab without a server.

## The Windows viewer

The exe is self-contained: it uses static CRT and needs only system DLLs. Run it in the
interactive desktop session:

```bat
Glide.exe                                     :: the app: your computers, Connect opens a session window
Glide.exe --viewer 192.168.1.50               :: dial the host directly (0.7's glide-client.exe command line)
Glide.exe --viewer 192.168.1.50 --no-listen   :: dial only
Glide.exe --viewer --listen 7420              :: only wait for the host (glide-host --connect PC:7420)
Glide.exe --viewer --connection "Studio Mac"  :: use a saved connection (and make it the default)
```

`glide-client.exe` and `glide-host.exe` will be removed in a later release. Until then they start `Glide.exe`
(`glide-client.exe ARGS` = `Glide.exe --viewer ARGS`), so 0.7 shortcuts and scripts keep working.

- **F11** or **Alt+Enter** toggles borderless fullscreen.
- `Glide.exe --viewer --mode fast|sharp|hybrid` picks the mode. The default is `hybrid` when the GPU decodes HEVC
  4:4:4.
- `Glide.exe --viewer --no-ctrl-as-cmd` turns off the Ctrl→Cmd remap.
- **Saved connections:** Glide menu or tray → *Computers…* manages the computers this viewer knows
  (config `connections` / `active_connection`); tray → *Connect to* switches between them, and
  `Glide.exe --viewer --list-connections` prints them.
- The viewer keeps its window open across disconnects and reconnects on its own.

See [`windows/README.md`](../windows/README.md) for every flag, `--probe`, `--bench` and the test
hooks.

### Sound and your microphone

The other computer's sound plays on yours. On a fast local network it is sent as it is; on a slow or distant connection
Glide compresses it (Opus). How much of it waits on your side follows the network by itself.

With a **Linux** computer, **Use your microphone on the other computer** in the menu lets its programs use your microphone, for calls
or dictation. It is off in every new session. A microphone stays in the bar while it's on, and is red
while a program there listens; click it to turn it off. It also goes off when your computer is locked or sleeps. If the system doesn't let Glide listen, allow it: on Windows
in **Settings > Privacy & security > Microphone**, on a Mac in **System Settings → Privacy & Security → Microphone**. Macs and Windows PCs [can't take a microphone yet](design/MICROPHONE.md).

### Where pasting doesn't work

Some fields take no paste. Click into the field, then choose **Type the clipboard** in the session's menu: Glide types the
text you copied on your own computer, up to 5000 characters. Any key or click stops it. It asks first if the text has line
breaks or tabs, since Return can send a message or run a command. On iPhone and iPad it is in
**More**. The other computer must support typed text. On Linux, Glide can type only characters
available in the host's keyboard layout. Check the result before pressing Return.

## iPhone and iPad

For your [first connection](../ios/README.md#first-connection), tap the computer's system under
**How to start pairing** for instructions. If the computer doesn't appear nearby, try **Search again**
or enter its address. If local network access is off, choose **Open Settings**.

After pairing, tap the computer's picture to connect. Tap the thin handle at the edge of the screen
to open the session bar.

### Touch, clipboard and sound

- On iPad, **Direct touch** clicks where you tap. On iPhone, **Touch and pointer** also lets you slide
  a finger to position the pointer, then tap while the ring is visible. Choose **More → Touch mode**
  to switch modes or use **Trackpad**. Glide remembers the choice for future sessions.
- When clipboard sharing is available, tap **Copy from** on the bar to bring selected text or a picture
  to your device. **Paste** sends an item the other way. Wait for one action to finish before starting
  another. If you copy something else on your device while waiting, Glide keeps the newer item.
- **Settings → Quality and sound → Start muted** is off by default. **More → Mute** and **Sound on**
  also change the setting for future sessions. If headphones disconnect and sound would switch to
  the speaker, Glide mutes open sessions without changing that preference. Choose **More → Sound on**
  when you're ready to listen.

### See the whole desktop without swiping

If the edges are out of sight, choose **More → Whole picture**. You may see borders. At this zoom,
the menu offers **Zoom in** or **Fill height**. These controls only change the view on your iPhone or iPad.

For larger text on a wide desktop, choose **More → Fill height** in a landscape iPad window. Swipe
sideways to see the edges. Glide remembers the choice between **Fill height** and **Whole picture**
under **Settings → Quality and sound → Fill height in landscape**. If filling the window would cut
off too much of the desktop, Glide offers **Zoom in** instead.

### Match a Mac to the iPad window (1.1)

When viewing a Mac on the iPad itself, open **More → Match iPad**. Glide remembers your choice for
that Mac and uses it instead of **Fill height**. To get **Fill height** back, choose **Use default zoom**.

- **Fit whole desktop** starts with the whole picture in view, even in a narrow window. It leaves the
  Mac's resolution alone and works with older Macs.
- **Resize this Mac display…** changes the resolution of your current desktop to fit the iPad window.
  Confirm with **Match iPad and remember**. The screen may flash and windows may move. If you see
  **No matching mode**, Glide shows the whole desktop with borders. Glide tries again when you
  turn the iPad or resize its window. It restores the previous
  resolution when you stop matching, switch displays or leave, unless someone changed it manually on the Mac.
- **Fit virtual display** sizes Glide's virtual display to the window. With a physical screen attached, this
  is a **separate desktop**. Move the windows you want onto it on the Mac. To add one, open Glide's
  **Settings → Display** on the Mac, turn on **Use a virtual display sized to the viewer**, choose
  **Add a Virtual Display** under **With a physical display attached**, then reconnect.

If resizing is missing, check that the Mac also runs Glide 1.1 or later. On the Mac, open Glide's
**Settings → Display**. The **Don't Change** mode blocks resizing. For a physical screen, turn on
**Restore the Mac's display mode when the viewer disconnects**. Mirrored screens and virtual displays
with a fixed size can't be resized.

### Find a computer and reconnect over a VPN

1. **On home Wi-Fi**, connect from the iPhone or iPad you'll take with you. Wait for the desktop to
   appear so Glide can learn other addresses for that computer.
2. **Back in Computers**, tap the computer's **name** under its picture. Expand
   **Other addresses** if shown. These are names and IP addresses saved on this device. Opening the
   list doesn't test them. If only `.local` names are saved, they may not work over a VPN.
3. **Away from home**, turn on a VPN that can reach the computer and tap the same **picture**.
   For `studio.local`, Glide can also try `studio`, a saved DNS name and private IP addresses.
   It checks the paired key each time. A [meeting point](#from-anywhere-with-your-own-server) is optional.

**To change the saved address**, tap the computer's name, edit **Address** and tap **Save**. Use a
computer name or IP address your VPN can reach. Include the port only if you changed it. Tap the
picture to connect. If the same computer answers with its paired key, you won't need a new code.

**To add a second address**, tap **+** (**Add a Computer**), enter the address and tap **Connect**.
If you see **Same computer as**, tap the new entry's name and choose **Combine with**. Glide keeps
the original entry and tries both addresses.

### Files on iPhone and iPad

Open **More → Files** in the session. Choose **Send files…** or **Send photos…**. If the computer
[shares its folders](#files-window), choose **Browse** followed by its name. Tap a file to download it,
or open a folder and use its **More** menu to send files there or create a folder.

- **Search this folder** filters the listed names. Tap **Select**, then **Select All** to pick
  every downloadable match. Check the count and tap **Download**. Selected folders include all their contents,
  even files whose names don't match. Changing the search or refreshing the folder clears the selection.
- Choose **Received files** here or in **Settings** to open downloads or save them to Files or Photos.
  They stay on this device until you delete them. Each time you open the list, tap **Newest first**
  to change the order. You can sort by arrival, name or size in either direction, even while using
  **Search received files**. Clear the search to see **Delete all**.
- Tap the cross beside the progress to cancel. If you leave Glide for more than 20 seconds, the transfer
  waits until you return.

### Frame rate, connection stats and shortcuts
<a id="frame-rate-and-shortcuts-11"></a>

- Under **Settings → Quality and sound**, **Frame rate** and **Resolution** start on **Automatic**.
  For new sessions, try **Up to 60 fps** or **Up to 30 fps**, or limit each picture to 2560 or 1920 pixels
  wide. Glide requests at most 30 fps in Low Power Mode or when the device gets too hot. It returns to
  your chosen limit when both conditions clear.
- **More → Connection → Show the numbers** compares **Actual** and **Requested** frame rate and
  resolution. **Received** counts data across all displays, including sound and files. It excludes
  network overhead and resets on reconnect.
- If the picture freezes, try **More → Connection → Refresh the picture**. If it keeps freezing,
  turn off **Settings → Connection → Use UDP for video** to try TCP for new sessions. By default
  Glide tries UDP and falls back to TCP.
- Above the keyboard, tap **Option** for a Mac or **Ctrl** for a PC, then use the arrows to move
  by a word or backspace to delete the previous word.
- For a shortcut, choose **More → Send keys**. To keep favorites handy, tap **Keyboard** in the bar, then
  the star above the keyboard. Tap up to three shortcuts, then **Done**. Tap a pinned shortcut to send it
  or **Edit** to change the list. Glide keeps separate lists for Mac, Windows and Linux on this device.

## Choosing between responsiveness and detail

On a Windows or Linux viewer, open **Picture** in the session menu and look under **Video bitrate per display**.
On a Mac, open **Controls → Video Bitrate**. Glide applies the choice during the session and remembers it
for future connections. On iPhone and iPad, [adjust resolution and frame rate](#frame-rate-connection-stats-and-shortcuts) instead.

| Preset | Target per display | When to use it |
|---|---|---|
| Automatic (default) | Chosen by the host | Start here. The host can account for picture size, frame rate and codec. |
| Low latency | 6 Mbps | Try this if scrolling or typing lags on a busy connection. Moving images may look softer. |
| Balanced | 20 Mbps | For everyday work and video when the connection has room for more detail. |
| High detail | 60 Mbps | For fine detail in motion on a fast network. If input starts to lag, lower the target. |

Actual traffic varies with the scene and connection. Open the stats overlay to check the current
rate and delay. If scrolling stutters or typing lags, see
[what the numbers tell you](LATENCY.md#when-scrolling-stutters-or-typing-feels-slow).

- **Windows and Linux:** choose **Picture → Stats overlay** or press **Ctrl+Alt+Shift+H**.
  The **session** clock shows elapsed time across all windows (hours, minutes, seconds).
  The **video received** total counts only that window's video bytes. Both reset on reconnect.
- **Mac:** choose **Controls → Stats Overlay**. **Stream received** shows the data received
  for that window's current stream.

If the computer struggles to show a large picture, try a smaller **Stream resolution** too.
On Linux, this control requires hardware decoding.

On a Windows viewer, **Stream mode** controls color detail separately. **Fast** favors responsiveness,
**Hybrid** sharpens text when the screen settles, and **Sharp** keeps full color detail in motion.
Hybrid and Sharp require compatible hardware. Switching modes keeps your bitrate choice.

## Every display at once

If the other computer has several displays, you can see them all. Open Glide's menu in the session window,
then *Display*, then *Show all displays*. It works in every direction between Mac, Windows and Linux, and needs
Glide 1.0 or later on both computers. With only one display there, or an older Glide, the menu doesn't have it. Nor does it for a Linux desktop where
somebody has to choose at the computer what is shown, since that is one display.

- **Each display gets its own window.** You can move and resize them as you like. The pointer goes from one
  to the next, and you can drag things from one display to another. Sound, clipboard and files work as before.
- **Full screen** is for all windows together. Each display goes to a monitor of yours, and neighbours stay
  neighbours. If you have fewer monitors than the other computer, the rest stay windows.
- **Close a window** and only that display stops. To get it back, choose the display in the same menu. Closing
  the last window ends the session.
- **If the network or the other computer gets busy,** the display you're working on stays smooth, and the others
  get fewer pictures per second.
- **A display that is plugged in** gets a window, and one that is unplugged loses it.
- **Touch, pen and controllers** work in every window. A finger or a pen stroke stays on the display where it began.
- **Display mode:** A Windows or Linux computer can fit its screen to yours, but not while all its displays are
  shown. Each display then keeps its own size, and the choice under *Display mode* counts again afterwards.
- Glide remembers your choice for each computer. Turn *Show all displays* off to go back to one window.

**On an iPhone or iPad** Glide shows one display until you ask for another, to save battery. Open the bar in a session and tap *Displays*:

- **A tap on a display** shows it in the same window.
- **Open in new window** (iPad) shows it beside the first, in Split View or Stage Manager. To close it, use the cross in that
  window's bar, or choose the display in the same menu again. Leaving the session closes all its windows.
- **Show on this iPad** (or iPhone) is there while a monitor is connected. The monitor keeps its display, and your screen shows
  another one instead of being a trackpad. Choose it again to get the trackpad back.

A display that can't be shown says so in its own window, and the others go on. Usually the graphics card has
no room for another picture then. In a session through Glide Cloud, the choice isn't remembered.

## Game controllers, touch and pen

From Glide 1.0 on, on both computers. What you connect to the computer in front of you works on the one you control:

| You control | Game controller | Touchscreen | Pen |
|---|---|---|---|
| a Windows PC | yes, if ViGEmBus is installed there | yes | yes |
| a Linux computer | yes, [once allowed](LINUX_HOST.md#game-controllers-touch-and-pen) | on GNOME and KDE yes, on Hyprland once allowed | yes, once allowed |
| a Mac | not yet | as a mouse | yes |

**Game controllers**

- Connect one before or during a session. Xbox, PlayStation and most others work, up to four at once, with rumble.
  Games on the other computer see Xbox controllers.
- They work there while the session's window has the keyboard. In another window, with the keyboard handed back, or
  while your computer is locked, the controller stays with your computer. On an iPhone or iPad they work while you see
  the session.
- If a controller can't work there, Glide says why when you press a button.
- To keep controllers on your own computer, turn off **Use game controllers on the other computer** in
  Glide's settings.
- **Controlling a Windows PC:** Windows takes controllers from another computer only through a driver. Glide uses
  ViGEmBus if another program has already installed it. It is no longer maintained, so Glide doesn't install it.

**Touch and pen**

- Fingers and pens arrive as what they are, with pressure and tilt if yours has them. Up to ten fingers at once.
- Where touch isn't possible, fingers work as a mouse: tap to click, hold still for a right click, move to
  drag, two fingers to scroll.
- A Mac takes the pen of a graphics tablet connected to it or to the computer you sit at.
- **On an iPad,** the Apple Pencil is a pen on the other computer, with pressure and tilt, and hovering if yours can.
  Where that computer takes no pen, it works as a mouse. Fingers keep the gestures of the app.

If you may only watch a computer, none of this is sent.

## Wake, lock, restart and hide the screen

You can do this from a Mac, a Windows PC or a Linux computer, and all but waking from an iPhone or iPad, under **More**.
What you can do depends on the computer you control.
Both need the same recent version of Glide. A view-only session has none of it.

### Wake a sleeping computer

Connect as usual. If the computer doesn't answer for 2 seconds, Glide wakes it and connects as soon as it is up.
In the computer list, **Wake** in its menu (on a Mac also the **More** button) does only the first part.

Glide learns what it needs the first time you're connected, so there is nothing to set up in Glide. It works only
when both computers are in the same network. Neither Tailscale nor a [meeting point](#from-anywhere-with-your-own-server)
can wake one from somewhere else. And the sleeping computer has to allow it:

- **Mac:** System Settings → Energy (on a MacBook: Battery → Options) → **Wake for network access**.
- **Windows:** in the network card's properties in Device Manager, on the **Power Management** tab, allow it to wake
  the computer.
- **Linux:** `sudo ethtool NAME` should say `Wake-on: g` for the network card.
- **All PCs:** many have a switch in the firmware (BIOS), often called *Wake on LAN*. After a shutdown, instead of
  sleep, it often works only with that, or not at all.

A network cable is the reliable way. Many computers can't be woken over Wi-Fi. Glide says so when it had no luck.

### Lock, sleep, sign out, restart, shut down

They are under **Power** in the session's menu. Sign out, restart and shut down ask you first. So does sleep, if you
couldn't wake the computer again from where you are. Programs on a Mac or a Windows PC are asked to close; one with
unsaved work can stop it, and you see its question. **Linux closes them without asking,** so save your work first.

After a restart, Glide waits up to 10 minutes and connects again by itself. That needs Glide to start there without
help: if the disk or the account asks for a password first, somebody has to type it at the computer. That is likely if
the screen there is hidden when you restart, because the computer locks first.

On Windows, sign in at the PC after a restart or sign-out. In a direct session, a paired Mac can
[unlock an existing Windows session or answer administrator prompts](WINDOWS_HOST.md#secure-screens)
if you enabled those permissions on the PC.

A **Mac** asks once, on its own screen, whether Glide may control *loginwindow*. Allow it there, or later in System
Settings → Privacy & Security → **Automation**. On **Linux**, only what the system allows without a password is in
the menu.

### Hide the screen

**Hide the screen of …** in the session's menu makes that computer's own screens black. You still see the desktop
in Glide. **Choose it again** to show the desktop there without locking the computer. On Linux, Glide supports
this only on Hyprland and Sway.

Somebody at the computer can always take it back:

| Computer | How to take it back there | What it can't hide or stop |
|---|---|---|
| Mac | Esc or a double-click. If Esc ends a screen saver, press it again | The mouse pointer can stay visible. While the cursor is in a password field, keys pressed there reach it, and only the double-click takes the Mac back. A display you plug in can show the desktop for a moment |
| Windows (10 version 2004 or later) | Esc, a double-click or Ctrl+Alt+Del, or touching the screen | The Start menu, notifications, administrator prompts and the on-screen keyboard show above the black. While a program that runs as administrator is in front, the keyboard and mouse there work, too |
| Linux with Hyprland or Sway | Any key, or moving the mouse | The black screen can't show instructions. While you type or move the mouse yourself, it can take up to half a minute until Glide notices somebody at the computer. If you don't pause at all, it holds your input back for 2 to 3 seconds now and then to find out. The picture goes on, and what you did arrives after that. A display you plug in shows the desktop until the computer is locked. The text consoles (Ctrl+Alt+F2) aren't hidden |

When somebody takes the screen back, Glide locks the computer and keeps the screen black until the lock screen
covers the desktop. On a Mac, a screen saver that you can dismiss without a password leaves the desktop hidden
underneath. For 10 minutes after somebody takes the screen back, nobody can hide it again.

If the connection ends, Glide gives you 10 seconds to reconnect from the same computer before it tries to lock the
other one. It also locks when you restart, shut down, sign out or put the computer to sleep from Glide, and when
Glide quits there.

The lock protects your desktop only if you need a password to get back in. Glide can't tell whether your Windows
account has one. On Linux you need a screen locker (hyprlock, swaylock or Omarchy's own). If you gave hyprlock a grace
period, moving the mouse during it opens the desktop without a password. A Mac set never to ask
for a password after locking (System Settings → **Lock Screen**) doesn't hide its screen.

Good to know, on every computer:

- **Sound still plays there.** Mute that computer if nobody should hear it.
- **Tools that change or press keys** (key remappers, macro tools): keys pressed there through one can reach the hidden
  desktop. Its Esc takes the computer back as well, on a Mac and on Windows. If one presses Esc by itself, that ends it, too.
- **Glide waits up to 5 seconds** for the lock screen, so nobody is shut out of their own computer. If it can't tell
  when the lock screen appears, it waits briefly after the computer reports that it's locked. If locking fails, or
  somebody there signs in before the black is gone, the desktop shows. If you're still connected, Glide warns you that the
  computer isn't locked and offers to lock it where it can.
- **If Glide hangs,** a helper locks the computer and closes Glide. **If Glide crashes,** the desktop can show
  for a moment before the helper locks it.

### Turn it off

On the computer being controlled: **Settings → Sharing** on a Mac, **This computer** in Glide's window on Windows and
Linux (without the window: [the settings file](LINUX_HOST.md#power-and-hiding-the-screen)). There is one switch for the power commands and waking, and one for hiding the
screen. Both apply at once.

## File transfer

Files and folders go both ways over the session's encrypted connection ([PROTOCOL.md §6](PROTOCOL.md)).
For the short version, and what to do when a transfer stops, see [Sending and recovering files](FILE_TRANSFERS.md).

- **From a PC to a Mac it controls:** drag files or folders from Explorer onto the Glide window, or use the Glide menu's
  *Files ▸ Send files to the Mac…* / *Send folder to the Mac…* (multi-select pickers). They land in
  `~/Downloads/Glide/` on the Mac, which posts a notification ("Received 3 files", click to show
  in Finder; the first time macOS asks to allow Glide's notifications) and lists them under
  the menu bar's *Recent Transfers*. Mails and attachments from Outlook, and files inside an open zip,
  can be dragged in the same way. Some programs can only hand such files over while Glide waits: the session window
  stands still until they are done. If a program never finishes, close that program.
- **From that Mac to the PC:** menu bar → *Send Files to Viewer…* (files and folders, multi-select), or copy
  files in Finder (Cmd+C) and press **Ctrl+Alt+Shift+V** in the viewer (Glide menu: *Files ▸
  Receive files copied on the Mac*). They land in
  `%USERPROFILE%\Downloads\Glide\`; a Windows notification opens the folder when clicked. While the
  Mac is locked, or clipboard sync is off in its **Settings → Sharing**, Ctrl+Alt+Shift+V gets nothing and says why.
- **From that Mac into any folder of the PC:** copy files or folders in Finder (Cmd+C), then press **Ctrl+V** in
  Windows Explorer. Their contents are sent only when you paste. Needs clipboard sync on, and
  Glide 0.9.4 or later on both computers.
- **Into any folder of a Windows or Linux PC that you control:** copy files or folders on your own computer, in
  Explorer, Finder or a Linux file manager, then paste them there. That PC gets their names and contents only
  when something there pastes them. More: [WINDOWS_HOST.md](WINDOWS_HOST.md#pasting-mac-files-on-the-pc).
- **From the computer you control into any folder of a Linux PC:** the same way round.
  A Linux PC with GNOME can't do either, because GNOME doesn't let Glide put files on its clipboard: send them instead.
- **Into any folder of a Mac:** copy files or folders on a Windows or Linux PC, then paste them in Finder (⌘V),
  whichever of the two controls the other. The first time, macOS asks whether Glide may access files on a network
  volume; allow it. The Mac needs macOS 15 or later. More: [WINDOWS_HOST.md](WINDOWS_HOST.md#pasting-pc-files-on-the-mac).
- **While a computer is locked,** nothing that a program copies on it reaches the other one, neither files nor
  text or pictures, also not after unlocking. What you copy on the other computer still arrives.
- **A Mac that controls a PC** sends and gets files too, by drag, from the Controls menu or with ⌃⌥⇧V: see
  [WINDOWS_HOST.md](WINDOWS_HOST.md#file-transfer).
- **On a Mac**, right-click a paired computer and choose **Show Files** to browse without opening its
  screen. During a session, use **Controls → Files → Show Files on the PC** (or **…on the Other Computer**).
  Double-click a folder to open it. Drag files out to download them or in to upload them.
  Beside **Search this folder**, Glide shows the selection count and download size. If the download
  includes a folder, it says **Size unknown**. See [which folders are shared](#files-window).
- **On an iPhone or iPad**, open **More → Files** to [send, browse or download files](#files-on-iphone-and-ipad).
  For pictures you can also use **Paste** in the session bar or **More → Copy from** with the computer's name.
- **Progress** shows as a line at the bottom of a Windows or Linux viewer. If all the files are empty, it
  shows their count and **0 bytes**. To cancel, press **Ctrl+Alt+Shift+X** or use the tray menu on Windows. On a
  Mac, choose **Controls → Files → Cancel File Transfer**.
- **If the connection is lost,** a transfer waits up to 30 minutes and goes on where it was once Glide is
  connected again. Disconnecting, quitting Glide, cancelling, or changing the file that is being sent ends it.
  A paste into a folder goes on too, if the connection is back within a minute.
  Files that were copied on the other computer go on once that computer is unlocked. Needs this on both
  computers; with an older version there, send the files again.
- Safety: received names are sanitized (no `..`, absolute paths, drive letters, device names,
  `:` streams, trailing dots, control or bidi characters), nothing is ever overwritten
  (`a (2).txt`, `Photos (2)`), each file is written to a temp file and renamed only after its
  SHA-256 verifies (in a synced folder, a program such as Dropbox may upload that temp file while it is
  still arriving; OneDrive and iCloud Drive don't), files are marked as downloaded (macOS quarantine, Windows Mark-of-the-Web),
  and nothing received is ever opened automatically. Symlinks and special files are never sent.
- Chunks only use spare capacity: the host pauses them while video is backed up, and on the viewer
  an input event never waits behind more than one 256 KiB chunk.
- Settings: host.json `"files": {"enabled": true, "receive": true, "folders": true, "downloadDir": "~/Downloads/Glide",
  "maxTotalBytes": 8589934592, "maxFiles": 10000}`; viewer config.json `file_transfer`,
  `file_receive`, `download_dir`, `file_max_total_bytes`, `file_max_files`.

### The files of this computer in a window
<a id="files-window"></a>

Your computer shows its files to every computer that is paired with it, unless you turn that off. They see
your home folder and the drives, with everything your own account can open there. They can get files and put files in any
of these folders.

- **You see it:** while a computer has them open, Glide's icon in the notification area, its tray menu and Settings →
  This computer say who it is, with *Disconnect*. On Linux a notification does, and `glide host`. Windows shows a
  notification with *Disconnect* each time a computer opens such a window (not when it is back within 5 minutes after a
  lost connection). Afterwards it stays as a note
  that this computer looked at files. After three in 5 minutes the others are told together. Another one says when files were put on this computer and how many, with *Show*. If notifications are
  turned off, or no program on your Linux desktop shows them (`notify-send`), only the icon, Settings and `glide host` say it.
  A Mac does the same as Windows, with its menu-bar icon and menu.
- **Turn it off:** Settings → This computer → *Show files to paired computers*; on a Mac Settings → Sharing; on Linux also `glide host files off`. It counts
  at once, also for a window that is open. Sending files in a session keeps working.
- **While this computer is locked,** or its sign-in screen shows, nothing is listed, sent or saved.
- **Left out:** Glide's own settings and keys, drives on the network, and links that lead out of these folders. A link
  from one of them to another works. Files that are only in
  the cloud (OneDrive, iCloud Drive) are listed, and are fetched only when somebody gets them.
- **On a Mac,** macOS asks you once whether Glide may see the Desktop, Documents, Downloads or a disk. Until you allow it,
  the other computer is told that it has no access. What other apps keep for themselves (`Containers` and
  `Group Containers` in the Library folder) can't be opened.
- **Good to know:** a computer that you paired can also put a file where the system starts programs from. It could do
  the same with the screen, but there you would see it. Pair only computers you trust as much as this one.

**Display mode** (`"display"` in `~/Library/Application Support/Glide/host.json`, or the menu):

| `mode` | physical display | virtual display (for the viewer's monitor size) |
|---|---|---|
| `automatic` (default) | untouched: keep physical displays as they are, the viewer scales the picture | `crisp` for normal viewers; for 4K-class viewers (≥ 3200×1800) `highDPIViewer`: `retina` (default, looks like 1920×1080) or `smooth` (looks like 2560×1440, downscaled) |
| `crisp` | opt-in: switched to a non-HiDPI mode matching the viewer 1:1 (1440p viewer → 2560×1440 @1x) | the same |
| `retina` | opt-in: switched to a HiDPI mode whose pixels match the viewer 1:1 (4K → looks like 1920×1080) | the same |
| `smooth` | opt-in: switched to a HiDPI mode that looks like ≤ 2/3 of the viewer, downscaled to fit | the same |
| `manual` | never touch the display mode | first mode only, never changed |

For the opt-in switches the largest mode ≤ the viewer's size (same aspect preferred) wins. Switches
are applied with `.forSession` scope before capture starts (mid-session: one re-capture →
VideoConfig + keyframe), and the previous mode is restored 10 s after the viewer disconnects
(`restoreOnDisconnect`, default true), or at once when you go back to Automatic. Changing the mode
yourself during a session pauses switching until the next session (and that mode is kept). See
[`DISPLAY_MANAGEMENT.md`](DISPLAY_MANAGEMENT.md).

**Virtual display** (on by default; `"virtualDisplay"` in host.json or the menu's *Virtual Display*
submenu). Glide never mirrors or rearranges your physical displays: with a monitor or the built-in
panel online it streams them as they are (`"whenMonitorAttached": "stream"`, the default). When the
Mac is headless (a Mac mini with no monitor, or a MacBook with the lid closed and no external
monitor), Glide creates a virtual monitor with the viewer's exact pixels and monitor refresh rate
(120/144 Hz viewers get a 120/144 Hz panel) and streams it 1:1, with no dummy plug. A 4K viewer gets
a panel that looks like 1920×1080 at HiDPI (3840×2160 px); a 1440p viewer gets 2560×1440 at 1x. The
**Display mode** policy above decides HiDPI or 1x.

The lid closing mid-session creates the virtual display (after 1.8 s, so a brief close creates
nothing); the lid opening again removes it half a second later and the session streams the built-in display.
On a Mac without a monitor the virtual display is the only screen and is kept between sessions.
`"whenMonitorAttached": "extend"` (menu: *Add an extra virtual display alongside physical
displays*) adds one beside your monitors instead. A `"mirror"` left in host.json by 0.8.2 or
earlier is read as `"stream"`. Opt out with `"enabled": false` or the menu.
It uses a private CoreGraphics API and falls back to the physical display if that fails. Check it
with `glide-host --virtual-display-selftest`. See
[`VIRTUAL_DISPLAY.md`](VIRTUAL_DISPLAY.md).

Only an authenticated viewer can replace the active session. Unauthenticated connections are
closed after 5 s without a valid ClientHello; at most 4 can be pending (2 per source IP), and a new
one evicts the oldest instead of being refused.

## Network model

The viewer normally connects to the host. A Mac host can also connect back to a Windows viewer.
If both directions are enabled, either can work. The viewer always sends the first handshake message.
For this Mac and Windows setup, video can also use UDP on port 7420 of the Mac and falls back to TCP
if UDP is blocked.

| Side | Listens | Dials | Turn listening off |
|---|---|---|---|
| **Host** | On :7420 | The PC, once it knows its address: `glide-host --connect PC[:PORT]`, `connect` in `host.json`, or the setup window | `"listen": false` in `host.json` (only with an address to connect to) |
| **Viewer** | On :7420 (`listen_port`) for a computer with reverse connect on ("Let the other computer connect to this PC"; off for computers you add) | The Mac, once it knows its address: a saved computer in Glide, or `Glide.exe --viewer MAC[:PORT]` | Turn reverse connect off in Edit, `--no-listen`, or `"accept_incoming": false` |

Giving a Mac address directly to `Glide.exe --viewer` enables both directions for that run unless
you add `--no-listen`. With `--listen [PORT]` alone the viewer only listens.

Windows and Linux viewers that only dial start retrying after 1 s. Repeated network failures double
the delay up to 30 s. Choose **Reconnect** to skip the wait. A Mac host calling a Windows viewer starts
with a 2 s delay and backs off to 60 s after repeated failures to authenticate.

**Example: a one-way firewall.** Say the Mac (192.168.1.50) is on a restricted network segment.
The firewall lets the Mac reach the PC (192.168.1.60) but blocks the other direction. The setup is:

- The host has `connect` set to `192.168.1.60:7420` (the address in the setup window), and
  `"listen": false` so nothing listens on the Mac.
- The viewer listens on 7420: `--listen 7420`, or the Mac saved with "Let the other computer connect
  to this PC" on (its dialing just fails).
- A Windows Firewall rule on the PC admits only 192.168.1.50 to `Glide.exe` at a fixed path.

Nothing listens on the Mac, and the PC accepts the connection only from the Mac.

### From anywhere, with your own server

Besides [Tailscale](TAILSCALE.md), there is a second way to reach your computers when you aren't at home: a **meeting point**, a small server on the internet that you or
somebody you know runs. [How to set one up](../meet/README.md). No port needs to be opened at home.

1. Paste the server's link into Glide on one of your computers: **This computer → From anywhere** in the settings, or `glide host anywhere LINK` on
   Linux.
2. Connect your computers once at home. Those you've paired get the link by themselves, and say so.

**On an iPhone or iPad** there is nothing to set up if the computer already has a server: connect to it once at home, and Glide knows it from then on. The details of
that computer show it as *Meeting point*. You can also paste the link in the app under **Settings → From anywhere**; a paired
computer without a server can then learn it at the next connection. Turning off **Connect from anywhere**
keeps the links but stops using or sharing them. Saving a link doesn't turn the switch back on.

From then on you connect as always. At home Glide takes the way through your own network, elsewhere the one over the internet, directly between the two
computers where the routers allow it and otherwise through the server. The server can't see or change a session
([what it does learn](PRIVACY.md#meeting-point-only-if-you-set-one)). The window with the other
computer's files works from anywhere too. Pairing only works at home.

To turn it off, press **Turn off** in the same place (`glide host anywhere off`). No other computer can turn it on again. A host that listens only on
Tailscale or on one address takes no server from others. Computers that an organization manages don't use one.

## Mac reference

**Permissions.** On the Mac you control, open **Glide → Settings → This Computer**. Choose **Allow…**
for **Screen Recording** first, then for [mouse and keyboard access](INSTALL.md#23-grant-screen-recording-and-accessibility).
To request both from Terminal, use the path to your installed copy so macOS grants access to Glide.

```sh
open -n -a ~/Applications/Glide.app --args --request-permissions
```

The command waits up to 10 minutes for access. A new Screen Recording grant takes effect
after Glide restarts. If offered, choose **Restart Glide** when you're ready to end open sessions.

**Configuration** is stored in `~/Library/Application Support/Glide/host.json` (mode 0600):

| key | meaning |
|---|---|
| `pairedViewers` | Viewers allowed to connect: `name`, public `key`, `paired` date (see Pairing above) |
| `salt`, `password` | v1 leftovers: no longer used (kept so a rollback to v1 still works) |
| `connect` | The PC's address (`HOST[:PORT]`). If it is set, the host dials the viewer as well as listening |
| `connectAtLaunch` | `false`: don't dial `connect` when the host starts; menu bar → Connect to *address* dials it (default `true`; `--connect` always dials) |
| `listen` | `false`: don't listen while `connect` is set, so nothing on the Mac accepts connections (default `true`) |
| `clipboard` | `{"enabled": true, "syncConcealed": false}`. `enabled: false` turns clipboard sync off; `syncConcealed: true` also syncs password-manager (concealed) pasteboard items to the viewer |
| `audio` | `{"enabled": true}`. `false` doesn't send the Mac's sound (like `GLIDE_NO_AUDIO=1`) |
| `display` | Display mode for sessions (see *Display mode* above) |
| `virtualDisplay` | Virtual display settings (on by default; see *Virtual display* above) |
| `files` | File transfer: `enabled`, `receive`, `downloadDir` (see *File transfer* above) |
| `tailscale` | `{"preferTailscale": true, "bindOnly": false}`. `preferTailscale` lists and dials Tailscale addresses first; `bindOnly: true` accepts connections only on this Mac's Tailscale addresses (`--tailscale-only`; see docs/TAILSCALE.md) |
| `udp` | `{"enabled": true}`. Video over UDP on port 7420, with TCP as the fallback. `false` keeps everything on TCP |
| `power` | `{"enabled": true}`. `false`: viewers can't lock, sleep, sign out, restart or shut down this Mac, and aren't told how to wake it |
| `privacyScreen` | `{"enabled": true}`. `false`: viewers can't make this Mac's screens black |
| `securityKeys` | `{"enabled": false}`. Experimental: `true` lets a connected PC lend this Mac its SSH agent (the keys of a YubiKey plugged into the PC), once the PC turns it on for the session. Settings → Sharing → *Let a connected PC lend its security keys (SSH)*; see docs/SECURITY_KEYS.md, *Using SSH agent forwarding* |

Every key is optional, and **Settings…** in the menu bar (⌘,) edits all of them except the v1
leftovers. Display mode, turning the virtual display on or off, `power`, `privacyScreen`, `securityKeys` and the login item apply at
once; clipboard, audio, file transfer and the virtual display's `whenMonitorAttached` and
`makeMain` apply from the next connection; `listen` after a restart.

```sh
H=~/Applications/Glide.app/Contents/MacOS/glide-host
"$H" --set-connect 192.168.1.60:7420         # also dial this viewer (the host keeps listening)
"$H" --pair                                  # open the 2-minute pairing window (see Pairing)
"$H" --paired                                # list paired viewers;  --unpair NAME|KEY removes one
"$H" --identity                              # this Mac's key fingerprint
```

The host's key is `host-key` in the same folder (0600; created on first start). Other flags:

- `--port N` (default 7420)
- `--connect HOST[:PORT]`
- `--no-listen`: don't listen (only with `--connect`); `--set-listen on|off` saves it as `listen`
- `--tailscale-only`: listen only on this Mac's Tailscale addresses; `--no-tailscale` ignores Tailscale
- `--allow-control on|off|status`: the *Allow this computer to be controlled* switch (tells a
  running Glide, or saves `allowControl` in `host.json`)
- `--login-item on|off|unregister|status`: start the app at login (the switch does this itself)
- `--agent-socket-path`, `--ssh-agent-setup`: print the SSH agent socket a session forwards the
  PC's agent on, and the lines that point `ssh` at it (docs/SECURITY_KEYS.md)
- `--fps N` (default 120)
- `--bitrate-kbps N` (0 means automatic)
- `--max-width PX` (default 3840)
- `--display ID`: the default display to stream (a `CGDirectDisplayID`; the host logs the list at
  startup). Without it the host streams the current main display. A viewer can pick another
  display for its session (Glide menu → Display, Ctrl+Alt+Shift+←/→), and so can the Mac's
  menu bar (Streamed Display); see PROTOCOL.md §3.5.

## Troubleshooting

- **The edges are missing on iPad.** Choose [Whole picture](#see-the-whole-desktop-without-swiping).
- **My windows disappeared after I chose Fit virtual display.** Open **Displays** and select
  the screen with your windows. To resize that screen, use [Match iPad](#match-a-mac-to-the-ipad-window-11).
- **The connection broke when I left Wi-Fi.** Bring Glide back to the foreground on your iPhone or
  iPad and give cellular data and the VPN time to connect. Glide pauses automatic retries while
  offline or in the background. Tap **Try now** between attempts or **Try again** if retries stopped.
- **It works at home but doesn't answer over the VPN.** Tap **More help** on the connection screen.
  Check that the computer is awake and the VPN can reach its network. If the VPN can't look up the
  [saved name](#find-a-computer-and-reconnect-over-a-vpn), try the computer's current IP address.
- **The computer refused the connection.** Check that Glide is running there and allows control.
  On your iPhone or iPad, tap the computer's name. If **Address** includes a port, compare it with
  the port in Glide on the computer.
- **Glide says the computer has another key.** Check the address and verify why the key changed on
  the computer itself before choosing **Pair again…**. Switching networks alone doesn't change the key.
- **Glide or a session window closed unexpectedly on Windows.** Paste `%LOCALAPPDATA%\Glide` into
  File Explorer and open `app.log`. Look near the time it happened (times ending in `Z` are UTC).
  For a viewer or host that exited, find its process number in `app.log` and match it to `pid=` in
  `viewer.log` or `host.log`. For an update, check `update.log`. The previous copy of each log ends
  in `.log.1`. A `Rust panic` line gives a source location, and an `unhandled exception` line gives
  a Windows code. Some crashes leave no last line. Check Windows Event Viewer under **Windows Logs →
  Application** for a faulting module and exception code at the same time. Before sharing an excerpt,
  remove [private details](PRIVACY.md#what-stays-on-your-computer) such as names and addresses.
- **Only one host can capture at a time.** A second `glide-host` interrupts the first one's
  ScreenCaptureKit stream. Before you run a host from the shell, stop the agent with
  `launchctl bootout gui/$(id -u)/<bundle id>`. Bring it back with
  `tools/install-host.sh`. Running `glide-probe` against the live host also takes over the active
  session.
- **Black screen or "capture unavailable" on a Mac host.** Check **Screen Recording** first. If
  access is granted, the display may be asleep, locked or changing modes. Glide keeps the session open,
  wakes the display and retries every 2 seconds. Mouse and keyboard input also wake it.
- **Screen Recording is on but Glide still asks for it.** The switch may belong to another copy or
  an older version. Choose **Fix Permissions…** in Glide's Mac menu bar. If prompted, move Glide to
  Applications and open it there first. Choose **Show This Copy in Finder** to locate the running app.
  Click **Allow…** beside Screen Recording. In System Settings, remove the old Glide entry with **−**,
  click **+**, add the copy you located and switch it on. Choose **Restart Glide** if offered.
- **I can see the Mac but can't control it.** Follow the [mouse and keyboard permission steps](INSTALL.md#23-grant-screen-recording-and-accessibility)
  on that Mac. The setting's name depends on your macOS version.
- **The pointer disappeared after pairing from a Mac.** If pairing finished while you were in
  another app, switch back to the Glide session to restore the pointer on the remote desktop.
  The other computer can hide it again.
- **⌘Tab or ⌘Space stays on the Mac.** In **Glide → Settings → General → Keyboard permissions**,
  allow mouse and keyboard access (Accessibility on earlier macOS versions) and switch back to
  the session. If macOS asks for Input Monitoring, you can also grant it there. You can still connect
  and type without either permission.
- **Blurry picture.** A Mac host can send fewer pixels than the window can show. The viewer then
  enlarges the picture to fit. The Windows viewer's **Picture size** setting (Match window,
  Up to 2560 wide, Up to 1920 wide) trades sharpness on big monitors for lower latency.
  Automatic leaves the Mac's physical display in its
  own mode and the viewer scales it; for a pixel-exact picture pick Crisp, Retina or Smooth (Glide
  switches the display and restores it on disconnect), or set the Mac display mode yourself so the
  captured size equals the viewer monitor:
  - **1440p monitor:** native 2560×1440 at 1x ("crisp") is the sharpest. "Looks like 2560×1440"
    HiDPI renders at 5120×2880 and gets downscaled, which is smoother but softer.
  - **4K monitor:** "looks like 1920×1080" HiDPI matches the monitor pixel for pixel.
  - **NVIDIA DSR/DLDSR:** with DSR on, Windows reports the DSR desktop size (for example
    3072×1728), so the host captures at that size and the GPU scales it down again. Turn DSR off
    for the Glide monitor, or pin the reported size with `GLIDE_VIEW=2560x1440`.
  - Keep Windows display scaling for the viewer monitor at whatever you like. Glide fits the
    whole desktop in the window and centers it. When the picture is close to native size or
    a whole multiple, Glide leaves a small border to keep text sharp.
- **Switching HiDPI modes from the command line.** `tools/display-mode.swift` lists and sets
  display modes, including the HiDPI duplicates that System Settings hides:

  ```sh
  swiftc -O tools/display-mode.swift -o ~/bin/glide-display-mode
  glide-display-mode                         # list modes (current first)
  glide-display-mode set 2560 1440 lodpi     # native 1x ("crisp")
  glide-display-mode set 2560 1440 hidpi     # "looks like 2560x1440" HiDPI ("smooth")
  glide-display-mode set 1920 1080 hidpi     # Retina 1:1 on a 4K monitor
  ```

  You can wrap these in a small `glide-res crisp|smooth|retina` script. The host notices the mode
  change and re-captures on its own.
- **Viewer says "Not paired" / "doesn't recognize this PC".** Pair it (Security → Pairing).
- **Viewer says "HOST KEY CHANGED".** The other computer showed a different key than the one paired. If you
  reset or reinstalled Glide there, choose **Unpair…** for it in the viewer's computer list and pair again;
  otherwise treat it as an impersonation attempt.
- **Viewer says the host "is probably still running Glide v1"** (or a v1 viewer says
  "unsupported protocol version 2"): update the other side.
- **No hybrid or sharp mode.** The viewer asks for full color only if its embedded 4:4:4 test clip
  decodes on the GPU. If Microsoft's HEVC Video Extensions are missing, **Settings → Picture and sound** has a
  button to get them; Glide notices them the next time it starts. Run `Glide.exe --viewer --probe` to
  see what the PC decodes. Glide tries again after an update of Windows, the graphics driver, the
  extensions or Glide itself, and at its next start if something failed that this PC should be able to do.
  To make it try everything now, delete `decoders.json` in `%APPDATA%\Glide`.
- **The picture is soft or slow on a PC without a graphics card**, such as a virtual machine. There the
  processor decodes the video, so Glide asks for at most 1920 pixels in width and 60 pictures a second,
  and for less if the processor can't keep up.
