# Changelog

All notable changes to Glide are recorded here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and Glide uses
[Semantic Versioning](https://semver.org/spec/v2.0.0.html). Before 1.0, a minor release
could change the wire protocol or the config files. From 1.0 on, only a new major version may do that in a way that older
versions can't work with.

Each release lists the wire protocol version it speaks (`docs/PROTOCOL.md`). The host and the
viewer must speak the same protocol version.

<!--
Pull requests don't edit this file: each one puts its entry into a file of its own in changelog.d/
(changelog.d/README.md), and `tools/release.sh fold` collects them under [Unreleased] before a release.
Write for testers and users: say what changed for them, not how.
-->

## [Unreleased]

## [1.1.1] - 2026-12-30

Glide 1.1.1 is the first public build of 1.1. It includes the changes from the 1.1.0 preview.
For Secure Screens, use the Windows MSI and Glide 1.1.1 on your Mac. The ZIP and Store editions
support ordinary desktop sessions only.

On iPad, choose **More → Match iPad → Resize this Mac display** to see the whole desktop without swiping.
Install Glide 1.1 on the Mac too. If the display has no matching resolution, Glide keeps the edges visible
with borders. The Mac switches back when you leave unless you changed the resolution yourself.

To reach a paired computer over your VPN, connect once on home Wi-Fi so Glide can learn its addresses.
Then open the same saved computer over the VPN. The VPN must have a route to that computer.

Glide 1.1 uses the same protocol version as 1.0 (v2). Linux remains a preview.

### Added

- Unlock a signed-in Windows PC or answer administrator prompts from a Mac. Install the all-users Windows MSI and grant each permission separately in **This computer**. Check the two words in the Mac's lock frame before entering credentials.

- **Mac, iPhone and iPad:** Longer file transfers now show the speed and about how much time is left. If a transfer stalls or reconnects, the estimate disappears until enough new data arrives.
- The desktop stats overlay shows how much each window has received. On Mac, each new stream counts its messages and UDP video datagrams. The main stream includes sound and files. Windows and Linux count encoded video only. Totals reset on reconnect and exclude network overhead, so your provider may count more.
- **Linux host (GNOME):** files copied on the viewer can now be pasted into GNOME apps (such as Files/Nautilus) via Mutter's clipboard session, automatically clearing the promise on session end or permission changes and re-offering after GNOME unlocks.
- iPhone and iPad: reach your paired computers from anywhere through a [meeting point](docs/USER_GUIDE.md#from-anywhere-with-your-own-server), a small server that you or somebody you know runs. The app learns it from your computer at the next connection, or you paste its link under **Settings → From anywhere**. Glide has no public server, and without a link nothing is contacted. Not yet tried between real home networks.
- iPhone and iPad: send files and photos to the other computer, look through its folders, download from them and send into them, under **More → Files**. What arrives is under **Received files**, where you can open it, save it or delete it. A transfer goes on after a lost connection if the other computer can do that.
- iPhone and iPad: **Paste** and **Copy from** the other computer also take pictures.
- On iPhone and iPad, search by name in the current folder or **Received files**. Use **Select All** to pick the matching files and folders you can download. Changing the search or refreshing the folder clears the selection.
- On iPhone and iPad, choose **Settings → Frame rate** to limit new connections to 60 or 30 fps. **Automatic** uses the screen’s maximum. **Show the numbers** puts the actual frame rate and resolution next to what Glide requested, with the video transport, round-trip time and decode time.
- On iPhone and iPad, tap the star above the keyboard to pin up to three shortcuts. Glide remembers your choices separately for Mac, Windows and Linux on this device.
- On iPhone and iPad, tap Option for a Mac or Ctrl for a PC to reveal shortcuts for moving or deleting a word at a time. You can hide the keyboard from any page of the key row.
- iPad: see [several displays](docs/USER_GUIDE.md#every-display-at-once) of the other computer at once. Under **Displays**, choose **Open in new window**: each display gets a window of its own, with touch, mouse, Pencil and keyboard. Needs Glide 1.0 or later on that computer.
- iPhone and iPad: with a monitor connected, **Displays → Show on this iPad** (or iPhone) shows a second display on the device while the monitor keeps the first.
- iPad: the Apple Pencil draws on the other computer as a pen, with pressure, tilt, hovering and the Pencil Pro's rotation. Where that computer takes no pen, it still works as a mouse.
- iPhone and iPad: game controllers work on a Windows PC or Linux computer that takes them, with rumble. To keep them on your device, turn off **Use game controllers on the other computer** in the settings.
- iPhone and iPad: lock the other computer, put it to sleep, sign out, restart it or shut it down, under **More → Power**. Glide asks first where work could be lost or somebody would have to go there. After a restart it connects again by itself.
- iPhone and iPad: **Hide the screen** in **More** makes the other computer's own screens black while you work. If that computer is ever left unlocked, Glide says so and offers to lock it.
- On iPhone and iPad, tap the magnifying glass or press ⌘F to find a saved computer by name or address. Tap the star to show only favorites. Press Return to connect when your search has one match.
- iPhone and iPad: open **Other addresses** in a paired computer’s **Details** to see the names and IP addresses Glide has saved on this device, with a tip for using a VPN when only a `.local` name is saved.
- On iPad, **More → Match iPad** can resize a supported Mac display for the window, fit a separate virtual desktop when the Mac offers one, or show the whole desktop with borders. Glide remembers the choice for that Mac and restores temporary resolution changes when you leave.
- **Linux host (GNOME, KDE, and portal):** supports typed text (`InputText`, e.g. from iPhone/iPad keyboards or "Type the clipboard") using the desktop's own keyboard layout via evdev keycodes and modifiers, including live layout selection on KDE and preserving viewer-held Shift.
- On Mac, use **Favorites only** (⇧⌘F) beside search to filter saved computers. Tailscale and organization computers still appear in their own sections.
- On Mac, press ⌘F in the Files window to find files and folders by name in the current folder. Press Escape to clear the search. Editing the search clears the selection.
- **macOS:** pasting files that were copied on a Mac goes on after a lost connection, also in the middle of a file, if the connection is back within a minute. This works between two Macs, whichever controls the other.
- On Windows and Linux, open **Settings → Keyboard and mouse → Session shortcuts** to see which keys control Glide during a session and what they do.
- Mac, Windows and Linux viewers can switch video bitrate during a session. Choose Low latency, Balanced or High detail, or leave Automatic on to let the host choose. Glide remembers the choice across connections.
- **Windows and Linux:** pasting files that were copied on the other computer goes on after a lost connection, also in the middle of a file, if the connection is back within a minute. This works whichever computer controls the other, and for files copied on a Mac, a Windows or a Linux computer.
- **Windows and Linux:** When you send or receive files in the viewer, longer transfers now show the speed and estimated time left. The estimates disappear if progress stalls and return once enough new data has moved.
- **Windows app:** when you install the all-users Windows MSI over a per-user Glide copy, Glide hands over cleanly once no remote session is active, verifies that your existing settings and pairings load before keeping the switch (rolling back to the previous copy if anything fails), and cleans up old per-user shortcuts and binaries safely.
- **Windows app:** **Settings → This computer** now detects custom Windows Firewall rules from a previous per-user install and lets you review and move them to the installed `Glide.exe` without widening narrowed rules, while keeping those narrowed rules intact across **Repair** and future MSI upgrades.
- **Windows app:** warns at start if both the Microsoft Store build and an MSI or zip copy of Glide are installed side by side (or if you open one while the other is already running), and identifies which build or program holds TCP port 7421 in **Settings → This computer** and `host.log` when the host cannot bind.

### Changed

- Glide now requires macOS 15 Sequoia or later. Mac releases include native Apple silicon code and still run on supported Intel Macs.

- Mac, Windows and Linux viewers suggest what to check when a connection or pairing fails. The Mac viewer points to Local Network settings if access is denied. Desktop diagnostics distinguish retries from sessions that never received video.
- Mac, Windows and Linux viewers keep text sharper when the picture nearly fits at native size or a whole multiple, even with borders. Windows also keeps edges crisp between those sizes.
- The empty computer list on Mac, Windows and Linux offers setup for either end of a connection. **Add and connect** starts a session right away. **Add only** saves the computer for later.
- On a Mac host, grant Screen Recording and mouse and keyboard access one at a time. **Fix Permissions…** in the menu bar reopens setup. On a Mac viewer, optional keyboard permissions are in **Settings → General**.
- On iPhone and iPad, **Copy from** and **Paste** sit together on the session bar when clipboard sharing is available. Both wait for the current action to finish. Glide keeps anything newer you copy on your device while waiting.
- On iPhone and iPad, nearby computers show their addresses. **Search again** repeats the search, and Glide explains how to open pairing on the other computer while it keeps trying.
- On iPhone and iPad, VoiceOver describes the pairing code, touch mode and file actions. Pairing, file lists and the scrolling keyboard row make more room for larger text.
- On iPhone and iPad, choose a default **Touch mode** in Settings. **More → Touch mode** changes the current session and saves the choice for the next one.
- On iPhone and iPad, **More help** now explains how to reach a paired `.local` computer over a VPN, when to connect once on home Wi-Fi, and how to retry after a connection fails.
- On iPhone and iPad, **Settings → Quality and sound** lets you limit the picture width and start muted. Under **Connection**, turn off **Use UDP for video** to use TCP for new sessions.
- On iPhone and iPad, Glide requests at most 30 fps per display in Low Power Mode or when the device gets too hot. If playback falls behind, the latest picture can still appear after the desktop stops moving.
- On a landscape iPad, Glide fills the height of the window for wide desktops. Swipe sideways or move the mouse to either edge to see the rest. Choose **More → Whole picture** to show the entire desktop. Glide remembers your choice.
- **Windows and Linux viewers (file paste):** if a paste waits more than 5 seconds without data from the other computer, Glide now shows a notice explaining that a Mac on the other side may be asking for permission to read the files (matching the Mac viewer).
- **Linux host:** multi-threads RGB-to-YUV scaling (`swscale`), cutting scaled 4K frame conversion time by ~4–7× on multi-core CPUs.
- **Linux viewer:** reuses the verified hardware decoder device context (Vulkan/NVDEC/VA-API) from startup probing instead of re-initializing it on first connect, avoiding initial frame queue overflows; `--viewer --bench` now benchmarks the detected hardware decoder on Linux.
- Mac hosts stop sending audio after a second of digital silence and resume when sound returns.
- In Hybrid mode, Mac hosts skip stale sharp frames when scrolling resumes and sharpen even a single edited line after the picture settles.
- Windows hosts resume capture sooner when a hardware encoder is slow. In Fast mode, the hardware encoder can refine text after scrolling stops.
- On a Mac host, hover over the menu bar icon to see who’s connected or browsing files. The menu explains when pausing disconnects everyone, lets you stop automatic retries without ending a session and puts stream statistics under **Connection Details**.
- Mac: Settings says beside both clipboard switches when each one counts: the one under **General** while you control another computer from this Mac, the one under **Sharing** while this Mac is controlled. Turning off only one left the other on.
- On Mac, both Glide menus show update progress or how to update your copy. Homebrew users can copy the upgrade command, including `glide-setup` when hosting is enabled.
- When a VPN cannot resolve a paired computer’s `.local` name, Glide can try the short name, saved DNS name and up to four additional LAN addresses without waiting for Bonjour to time out. It can also try other ports paired with that computer. Glide checks the paired key on every route.
- **UDP video (all viewers):** after packet loss or a brief network pause, viewers now skip past incomplete older frames as soon as a newer base keyframe arrives complete instead of waiting for the older frames' deadlines (~200 ms faster pause recovery).
- Windows logs identify the process that stopped and, when available, the source location or exception code. [Troubleshooting](docs/USER_GUIDE.md#troubleshooting) explains where to look.
- On Windows installations with built-in updates, Glide shows the download size and when it’s checking the files. You can cancel while the download is waiting for a reply.

### Fixed

- On Windows, Reset keeps each computer’s reverse-connect setting. New saved addresses still default to dial only.
- On Windows and Linux, an invalid entry in viewer settings no longer clears other saved computers, pairings or address restrictions. If one file transfer limit is invalid, the host and viewer keep the valid limit.
- Windows and Linux hosts report when a request for copied files finds no files or exceeds the transfer limits.
- Windows and Linux viewers reconnect after 20 seconds without a ping reply, even if video keeps arriving. When only dialing, retries start a second apart and back off to 30 seconds. **Reconnect** skips the wait.
- Mac, iPhone and iPad viewers send pings twice a second. A busy Mac window no longer holds them up.
- With a meeting point, Glide can retry a direct UDP connection after lost probes or a router address change. If the relay drops, pending data can continue over the direct path.
- Viewers keep the previous pointer shape when a cached image is missing and pick up changes to the pointer tip. The Windows viewer keeps the pointer hidden in relative mouse mode.
- **Linux host (GNOME):** a connection that is only for looking through files no longer keeps GNOME from locking automatically on idle.
- **Linux host (GNOME):** a screenshot copied right after files were copied on the viewer reaches the viewer too, and what is copied here after those files isn't replaced by them when the screen was blank in between.
- **Linux host (GNOME and portal):** typed text is offered to the viewer from the start of a session. Before, the host said what it can type before the desktop had given it a keyboard, so the viewer never sent any.
- On iPhone and iPad, unpaired computers can appear nearby again after you save them. A code confirmation applies only to the attempt that showed it.
- After sleep or a network change, iPhone and iPad viewers check the session and retry sooner if it stops responding. Automatic retries wait while the device is offline or all session windows are in the background.
- On iPhone and iPad, disconnecting a keyboard or leaving the window releases held keys. Hiding the keyboard releases locked onscreen modifiers. Onscreen shortcuts respect physically held modifiers, and a one-key shortcut no longer affects the rest of a text entry.
- On iPhone and iPad, slow pointer movements start more precisely and drags end where you lift your finger. Pinching keeps the picture under your fingers, and a third finger no longer interrupts a pinch or scroll.
- On iPhone and iPad, saving a server link leaves **Connect from anywhere** off if you turned it off.
- On iPhone and iPad, playback resumes with fresh sound after a call when iOS allows it. If headphones disconnect and sound would switch to the speaker, Glide mutes open sessions. Tap **More → Sound on** to listen again.
- **Linux host:** closing a session no longer waits for another PipeWire retry tick when PipeWire is unavailable.
- **Linux viewer:** decoded frames that arrive while all Wayland buffers are busy are retained and painted once a buffer frees, and unplugged monitors are removed on `wl_registry::global_remove` instead of leaving stale duplicates behind.
- **Windows and Linux viewer:** the `the host's screen` log entry now includes `unsure` when the host reports an uncertain screen state.
- **macOS:** `install.sh --uninstall --purge` and `glide-uninstall --purge` remove the full `dev.brandino.glide.host` preference plist, and `glide-probe` handles `--help` and rejects unknown options instead of treating them as a hostname.
- **Linux host (portal):** closes an open portal permission prompt immediately if the viewer disconnects before it is answered, and drops ended portal sessions outside the state lock.
- **Linux (`glide host`):** running `glide host` (or `glide host status`) in a terminal while Glide's window is open now queries the running app for the host's live status instead of silently omitting the address, key, active connection, and update lines.
- **Linux viewer (GNOME, multiple displays):** shortcut inhibition is now requested only when each display window gains focus (and kept while active), avoiding stacked GNOME "inhibit shortcuts" dialogs when several display windows open at once.
- **Linux viewer:** honors XKB modifier remaps (such as `altwin:swap_alt_win`, `ctrl:swap_lalt_lctl`, and `ctrl:swapcaps`) instead of always sending the raw physical modifier keycode.
- Mac viewers play short sounds through to the end and discard old audio when the host changes channel count or stops sending sound.
- On Windows, playback and sound capture follow the default output device. When the output returns, playback catches up with the picture. A Windows viewer sharing its microphone with a Linux host follows the default input for calls.
- On Mac, repeated copies of the same formatted text or image in quick succession sync once. Incoming items leave newer local copies alone. Turning off sharing of private items also stops a private image still being converted.
- On a Mac viewer, holding a key through a reconnect or window change no longer starts typing in the session. Clicking to recapture the keyboard no longer leaves the next drag stuck. After granting shortcut access, switch back to the session to retry.
- On a Mac viewer, scrolling follows the pointer. Trackpad momentum stops when you leave the picture, and switching to a mouse preserves the first wheel notch.
- If the viewer changes while you choose files on a Mac host, Glide cancels the send and tells you why.
- Mac: when files were copied on the other computer and macOS doesn't let Glide paste them, or still asks whether it may, ⌘V no longer pastes what was on this Mac's clipboard before. It pastes nothing then. Something that you copy on this Mac meanwhile stays.
- Mac: the steps for the permissions say that macOS may want an administrator's password, and that the last button can be called **Unlock**.
- Mac: a Glide that quits gives its port to the next one at once, so after logging in or an update the window no longer says "Address already in use" for some seconds.
- Mac: when macOS 27.3 or later lets Glide use only some apps (**Choose Apps**), a session now says why ⌘Tab and other system shortcuts stay on this Mac, and how to change that. The log says it, too; before, it claimed that they go to the other computer.
- Mac: the list of computers follows a session that is open: a computer that was just paired or connected no longer shows "Not paired yet" or "Never connected" until you click on the list.
- Mac: VoiceOver says what kind of computer a saved one is before the first connection when Tailscale knows it, and an entry without a name in `viewer.json` is shown with the computer's name or its address.
- Mac: after a lost connection, the message in the session's window calls the other computer by the same name as the window's title.
- Mac: the message that a paste in Finder failed stays until you are back in the session. Finder's own message could cover it until it was gone.
- Mac: a very small picture no longer makes the session's window too small to read the messages in it.
- On Mac installations with built-in updates, **Check Again** retries a failed check without starting an installation.
- The Mac viewer restores an invisible pointer when you return to the desktop or turn off Relative Mouse. The next pointer update from the other computer takes effect as usual.
- The Mac USB controller can resume an idle read after repeated pauses without exhausting the pending request limit. USB redirection remains disabled.
- Glide on Windows keeps copies from a previous session out of a new connection. When you copy again quickly, Glide waits for the latest copy before sharing text or listing files for paste. Text also syncs when an app puts an empty file list alongside it.
- On Windows, clicks and the remote pointer stay aligned when you move monitors or change display scaling. If a Windows host can’t capture a newly selected display, it retries and returns to the previous display when available.
- On Windows, Glide keeps existing sign-in entries if it can’t save settings during migration. It waits for the host to start before opening pairing and retries if a host it started fails to report its status within a minute.
- On Windows, `install.ps1` checks release files before closing Glide and attempts to restore replaced files if installation or the version check fails. It protects unreadable or concurrently edited settings and guards against accidental downgrades when installing the latest release.
- The Windows MSI reports invalid values for its five on/off switches before replacing an existing installation.
- **Windows and Linux:** In Computers, press Ctrl+F or Alt+S and type to search. Enter connects when there’s one match, even if you type quickly. With several matches, use the arrow keys to choose one first. Escape clears the search and keeps the Favorites filter.
- **Windows MSI installer:** gave the Domain-profile Windows Firewall rules distinct names (`Glide (Domain)` and `Glide (reverse connect, Domain)`) so they are no longer overwritten by the Private-profile rules during installation, and recognized the MSI's Private + Domain rule pair in Glide's firewall status check.
- **Windows MSI installer:** upgrades now remove the previous version inside the new install's transaction (`Schedule="afterInstallInitialize"`), so an upgrade that fails or is cancelled halfway rolls back and restores the previous Glide instead of leaving Glide uninstalled.
- The Windows updater offers only releases with a Windows download. Retrying a failed check looks again without installing anything. Glide waits for the update helper before closing viewer windows and leaves unrelated programs in the same folder running if an update fails.
- On Windows viewers, scrolling follows the pointer even when you move and scroll quickly. If another window interrupts a drag, Glide releases the mouse buttons on the remote computer.
- On Windows and Linux viewers, holding a key and then pressing a modifier no longer turns a repeat into a Glide shortcut. The viewer also does less work to catch up with rapid mouse movement.

### Security

- Glide rejects malformed pairing messages and limits how much encrypted data it reads while waiting for confirmation. Windows and Linux identify unexpected pairing and sign-in messages by type in diagnostics without logging their contents.
- **Windows** now uses the all-users Glide MSI in Program Files to start or stop sharing USB devices. If Glide can't verify that installation, it explains how to install or repair it. Firewall repair and attaching devices already shared still work without the MSI.

## [1.0.0] - 2026-12-27

Sit at one computer, use any other. Glide 1.0 connects Macs, Windows PCs and Linux PCs in every direction. Computers in
the same network find each other when you pair them, a PC no longer needs a graphics card, and files, formatted text,
sound and every display come along. From elsewhere it works with Tailscale, or with a small server of your own. Glide
doesn't run a public one.

Much of this is new. [What works today](https://github.com/sudoBrandino/glide#what-works-today) says what hasn't been
tried on real computers yet, such as hiding the screen, waking and restarting, the microphone, and a PC without a
graphics card. Linux is still a preview. Administrator prompts and sign-in screens of a Windows PC still need somebody
there.

**Before you update**

- **Mac: update from 0.9 when you're at that Mac.** 1.0 is signed with another certificate, now one from Apple, so macOS asks
  for both permissions once more. Until somebody allows them there, nobody can see or control this Mac. `install.sh` says
  so first, and asks when you run it over SSH or from another computer. Later updates keep both permissions.
- **If Glide is already switched on in one of those two lists,** that was for 0.9 and doesn't count any more, and switching
  it off and on doesn't help. Select **Glide** there, click **−**, then **+**, and choose Glide in Applications. The steps that
  Glide shows beside System Settings say so, too.
- **Mac, with the `.dmg` while Glide runs:** double-click Glide in the window that opens, and choose **Install 1.0.0**. If you
  would rather drag it to Applications, quit Glide first: macOS doesn't replace an app that is in use.
- **Mac, replacing the app by hand: open Glide once before you restart.** macOS doesn't start the new app at login until it
  has run once.
- **Linux:** a Glide that is running goes on with the old version until you sign out and in again. After this update it
  starts again by itself.
- Most of what is new needs Glide 1.0 on both computers. Older versions still connect: protocol version 2 is unchanged.
- 0.9.8 was not published. Its changes are part of this version.

### In short

- Any computer to any other: a Mac, a Windows PC or, as a preview, a Linux PC, whichever you sit at.
- Computers in the same network that wait to be paired show up by themselves.
- Glide works on PCs without a graphics card or the HEVC extensions.
- See every display of the other computer at once, each in its own window.
- Copy files on one computer and paste them in any folder on the other.
- Copied text keeps its fonts, colors and links.
- Slow and far connections stay connected, and typing stays quick there.
- Wake, lock or restart the other computer, or hide its screen while you work (on Linux, only with Hyprland or Sway).
- Game controllers, touchscreens and pens go along.
- Reach your computers from anywhere with a small server of your own, or with Tailscale as before.
- Glide can update itself on a Mac and on Windows, if you say yes when it asks.
- Update a Mac when you're at it, because macOS asks for Glide's two permissions once more.
- The Mac app is notarized by Apple, so macOS no longer blocks it.

### Added

**Any computer to any other**

- Every pair is possible now, also two Macs, two PCs, and Linux on either side. An address without a port is enough: Glide
  looks for a Mac, a Windows PC and a Linux PC there and remembers what it found. Computers on Tailscale are all listed,
  whatever they run, and the list says which system each one has.
- **Computers nearby:** start pairing on the other computer, and it shows up in **Add a computer** on Windows, Mac and
  Linux. One click fills in its name and address, and the six digits decide, as before. A computer announces its
  name only while its pairing window is open. In another network, or over Tailscale, type the address.
  [What it announces](docs/PRIVACY.md).
- You pair two computers once. At a new address or under another name, Glide knows a paired computer by its key and
  connects without a new code. Two entries for the same computer can be combined.
- When your router gives a paired computer a new address, Glide finds it again by its name in your network.
  [How it works](docs/WINDOWS_HOST.md#when-a-computers-address-changes).
- Two computers in the same network talk to each other directly, even if a VPN is on or the saved address is the VPN's.
  [How it works](docs/WINDOWS_HOST.md#the-direct-way-comes-first).
- Reach your own computers from anywhere, without Tailscale and without opening a port on your router. You need
  [a small server of your own](meet/README.md): paste its link into **This computer → From anywhere** on one computer,
  and those paired with it get it the next time they connect. The computers connect directly where the routers
  allow it, and through the server otherwise, which can't read or change anything. Off until you set a link.
  [What the server learns](docs/PRIVACY.md#meeting-point-only-if-you-set-one).
- A Windows PC without a graphics card, such as most virtual machines, can be controlled. The processor makes the
  picture, so it's less smooth on a large display.
- Intel Macs with macOS 14 or later, from the same download. They can't send full color. No real Intel Mac with a
  graphics encoder has been tried yet. [What's different](docs/INSTALL.md#before-you-start).

**Picture and displays**

- See every display of the other computer at once. **Show all displays** in the menu opens a window for each, and in full
  screen each gets a monitor of its own. The pointer and what you drag move from one to the next. Closing a window
  stops only that display. [How it works](docs/USER_GUIDE.md#every-display-at-once).
- Sharp text in full color in more directions: from a PC with an NVIDIA graphics card, and on Macs that decode HEVC
  4:4:4 in hardware. While the picture moves it stays fast; once it settles, it comes in full color, by itself.
- A PC you control gets a screen that fits yours: its monitor takes the resolution and text size that suit your screen
  best, and everything is as before when you leave. Not while somebody uses the PC or a full-screen game runs. The
  viewer's menu has the choices. [More about it](docs/WINDOWS_HOST.md#a-screen-that-fits-yours).
- Mac: **Controls → Display Mode** sets how the other computer shows its display, for this session.

**Files and clipboard**

- Copy files on one computer and paste them in any folder on the other, in every direction between Mac, Windows and
  Linux. Only a paste sends the contents. Pasting on a Mac needs macOS 15 or later, and the first time macOS asks whether
  Glide may access files on a network volume: allow it. On macOS 14 and on GNOME, files go through the Downloads folder.
  If the other computer stops answering, a Mac says that it is waiting. If a paste ends early there, Glide names the file that
  isn't complete, because Finder can leave it there at its full size.
- Files you drag or send go on where they were after a lost connection, for up to 30 minutes. A paste may have to be
  started again.
- Mac: **Show Files** on a paired computer opens a window with its files, with or without its screen. Drag files out and
  in. The other computer says who has its files open and when files were put there, can disconnect them, and can turn this
  off.
- Drag files that aren't on your disk onto a session: mails and attachments from Outlook or Mail, files inside an open
  zip on Windows, and pictures from Photos or a web page on a Mac.
- Copied text keeps its look on the other computer: fonts, colors, tables and links. Glide takes out what would load
  something or tell where the text came from: pictures inside it, scripts, links to files, the address of the page.
- **Type the clipboard** in the session's menu types the text you copied, for fields that take no paste. Up to 5000
  characters; any key or click stops it. If a program doesn't take all of it, Glide says that some may be missing. Not on
  GNOME and KDE yet.

**As if you were there**

- **Wake** a sleeping computer: connect to it, and Glide wakes it first. It works in the same network, if the computer's
  settings allow it, and Glide says why when it can't. [How to set it up](docs/USER_GUIDE.md#wake-a-sleeping-computer).
- **Power** in the session's menu: lock, sleep, sign out, restart and shut down the computer you control. After a restart
  Glide connects again by itself.
- Choose **Hide the screen** to make the other computer's screens black while you work. You can do this on a Mac,
  on Windows 10 version 2004 or later, and on Linux only with Hyprland or Sway. When somebody takes the screen back,
  Glide keeps it black until the lock screen covers the desktop, up to 5 seconds. On a Mac, dismissing a screen saver
  without a password leaves the desktop hidden. If you disconnect, Glide waits 10 seconds for you to reconnect before
  it tries to lock the computer. [What can still show](docs/USER_GUIDE.md#hide-the-screen).
- Game controllers work in games on the computer you control, with rumble: on a Linux computer
  [once you allow it](docs/LINUX_HOST.md#game-controllers-touch-and-pen), and on a PC that already has the ViGEmBus
  driver. Not on a Mac yet. [How it works](docs/USER_GUIDE.md#game-controllers-touch-and-pen).
- Fingers and pens work on the computer you control as what they are, with pressure and tilt. A Mac takes pens, and
  fingers there work as a mouse.
- Programs on a Linux computer can use the microphone of the computer you sit at. **Use your microphone on the other
  computer** in the session's menu turns it on; it is off in every new session, a sign shows while it's on, and either side
  can turn it off. Windows PCs and Macs [can't take a microphone yet](docs/design/MICROPHONE.md).

**Updates**

- Mac and Windows: Glide can update itself. It asks once whether it may look for new versions, shows what is new, and
  installs it with one click. If the new version doesn't run well, the old one comes back. Pairings and settings
  stay. The Microsoft Store, Homebrew, the `.msi`, the `.pkg`, organizations and Linux package
  managers update it as before. [More](docs/INSTALL.md#5-update).
- Update an older Glide on the computer you control from the session's menu. **Let paired computers update Glide here**
  in its settings turns that off.

**Linux (preview)**

- Packages for Omarchy, Arch, Ubuntu 24.04 and 26.04, Debian 13, and Fedora 44 and 45. `install.sh` installs and updates
  them, and `glide update` says how Glide gets a new version. [How](docs/LINUX_HOST.md#install).
- A window as on Windows: your computers, the settings, and this computer, where you turn on that others may control it,
  open the firewall and pair them without a terminal.
- Control your other computers from Linux: picture, keyboard, mouse, sound, clipboard, files and every display, from the
  window or with `glide connect`. [How to use it, and what doesn't work yet](docs/LINUX_HOST.md#control-another-computer).
- GNOME and KDE Plasma, not only Hyprland as in Omarchy, tried in virtual machines: Ubuntu 26.04 with both, Fedora 45 with KDE.
  GNOME ends the connection when it locks. [What each desktop allows](docs/LINUX_HOST.md#gnome-and-kde).
- A Linux computer you control takes and gives files, sends its picture over UDP where it can, and gets an extra screen
  exactly as large as yours while you are connected, also without a monitor.
  [More about the screen](docs/LINUX_HOST.md#a-screen-that-fits-yours).
- Glide opens the firewall (ufw, or firewalld on Fedora) only for private networks and Tailscale, and says what a Linux
  computer asks for after a restart before it can be reached. [What helps](docs/LINUX_HOST.md#after-a-restart).

**Also**

- Glide lists the open source software and fonts it contains, with the licenses: **Settings → General → Licenses…** on
  Windows, **Glide → About Glide → Licenses** on a Mac, `glide --licenses` on Linux.
- In development: an app for iPhone and iPad. It isn't in the App Store yet; [how to build it](ios/README.md).

### Changed

- The Mac app is signed with an Apple Developer ID and notarized by Apple, so macOS no longer blocks it the first time and
  the way through **Open Anyway** is gone.
- Mac: the `.dmg` opens as a small window that says what to do, with Glide on the left and Applications on the right.
  Opened straight from there, Glide first offers to move itself to Applications: it can only be controlled from there, so
  macOS asks for the permissions once and for the right copy.
- Mac: Glide leads you through the new way macOS 27 allows the mouse and keyboard. The permission that was called
  Accessibility is **System & App Protection Override** from 27.3 on and takes several clicks, which Glide shows beside System
  Settings. If System Settings stays on another page, **Open the Right Page** in these steps gets you there. If only some apps
  were allowed (**Choose Apps**), Glide says so and starts again.
- Windows: any PC can show another computer's screen. Microsoft's HEVC Video Extensions and a graphics card that decodes
  HEVC are no longer needed, only better; **Settings → Picture and sound** says if they would help. Without a graphics card
  you get at most 1920 pixels in width and 60 pictures a second.
- Mac, controlling a PC: the picture travels over UDP, as it already did the other way round, so a lost packet no longer
  freezes it for a moment. Its bitrate follows what the network can carry, and where UDP doesn't get through, it uses
  TCP as before.
- Mac, controlling another computer: a picture that nearly fills the window keeps its exact pixels, with a thin black
  border, and dark and middle tones are no longer shown lighter than they are.
- Sound over slow or distant connections is compressed and takes about a tenth of the bandwidth. Glide decides that by
  itself.
- The pairing question says what to do on the other computer: type the code on Windows and Linux, compare it on a Mac.
  It only said to compare, but Windows and Linux ask for the code. On a Mac the code is as large as on the other side.
- *Unpair* is the word wherever a pairing ends, and *Remove* where a computer leaves your list. Unpairing forgets the
  computer at every address it was reached at, and the question before it says when it was paired and shows its key. Each
  entry in a computer's menu says what it does.
- Windows: adding a computer needs its address. One that can only connect to yours has a choice of its own, **It connects
  to this PC instead**.
- Windows: **Quit Glide** in the notification area closes everything, also open windows and connections. It asks once, and
  only while something is connected.
- Windows: a calmer window. Gray surfaces instead of blue ones, one blue button at a time, and a dot instead of a picture for
  each computer. **Connect** is a plain word until the pointer or the selection is on it.
- Windows: clearer words in the settings, dates as your system writes them, and **This computer** next to **Settings** at the
  bottom of the window.
- Texts no longer take the other computer for a Mac, or for a PC, where it can be either. When a computer doesn't answer,
  isn't found or isn't paired yet, the advice fits it.
- When you control a computer that is locked, or a PC that shows an administrator prompt or another user's desktop,
  Glide says so instead of leaving a stopped picture. What you type at a stopped picture isn't sent, so it can't end up in
  another window later. The lock screen of a Mac or a Linux computer can be seen and unlocked from where you are.
- Turning clipboard sync off or on during a session works at once on both computers.
- Mac: with clipboard sync turned off in **Settings → Sharing**, files copied there aren't sent any more either. Glide on
  the other computer says why. Windows and Linux already did this.
- A partly received file is named `.tmp` in its hidden folder, so OneDrive and iCloud Drive don't upload it before it is
  complete. What a crash leaves there is deleted when Glide starts again.
- The log of a PC or Linux computer being controlled (`host.log`) says once a minute how the picture is doing, and at the
  end whether the other computer disconnected or the connection was lost.
- Mac: the `.zip` download has only the app's own files in it.

### Fixed

**Connection, picture and sound**

- Over a slow or far connection (a VPN, mobile data) the session stays connected. Before, the other computer sent more than
  the line could carry, and the Mac gave up after 6 seconds. Now Glide finds out within a moment what the line carries
  and stays just below that, in every direction, so typing and the pointer stay quick. It remembers a slow line for the next
  connection.
- When a connection stands still for a moment, the video waits for up to about a second and then shows the newest picture.
  Before, it moved to a slower way for 10 seconds or more, with a delay of up to several seconds.
- When the computer you control stops answering, the window says so after 3 seconds. Before, the picture just stood
  still, for up to 6 seconds on a Mac and 15 on Windows and Linux. A Mac no longer says that the connection is lost while the
  picture still arrives.
- Sound no longer breaks up for a moment when the network is uneven.
- Windows: on a PC without Microsoft's HEVC Video Extensions the window stayed black. If a decoder stops working during a
  session, Glide switches to another kind of video by itself.
- Mac: the connection no longer ends when this Mac can't decode the picture for a few seconds, for example right after the
  start.
- Controlling a PC whose graphics card keeps failing at HEVC: Glide sends H.264 instead of trying forever.
- Controlling a computer with a very large display from one that uses H.264: the picture is made small enough for its
  decoder.
- Windows: the picture of a monitor turned to portrait was turned the wrong way.
- Windows: when the display can't be captured, Glide no longer always blames the secure desktop.
- Windows viewer: the computer you control always learns at once how large your screen is. Sometimes its screen didn't fit
  yours until you changed the size of the window.

**Keyboard and mouse**

- When the other computer's network goes away, a PC or a Linux computer that is controlled lets go of held keys after
  2 seconds and ends the session after 15. Before, a key could stay pressed and the session open for minutes.
- When you control a Windows PC and move the mouse, click or press a key, Glide now asks Windows to end the screen
  saver. Before, it ran on until somebody ended it at the PC. If it asks for a password, Windows locks the PC.
- From one Mac to another, ⌘ and ⌃ no longer arrive swapped: ⌘C copies there, too.
- Linux computer being controlled: scrolling with a touchpad follows that computer's touchpad settings.

**Mac app**

- After you turned **Allow this computer to be controlled** off, quit Glide and turned it on again, macOS could refuse to
  start Glide at the next login. Glide tries again until macOS accepts it, and warns when nothing is set up to start it
  at login.
- On macOS 27, **Settings** shows its tabs again. They were only behind a *»* button.
- The computer list says what each computer is, and all have the same plain symbol. A Linux computer was called a Windows PC.
- With many computers, the list no longer starts with its first one half hidden, and **Connect** stays at the right.
- In **Settings**, the choice for the virtual display is no longer cut off, and **This Mac's key** says that it is shown
  when sharing is on, instead of "?".
- The connection bar in full screen shows longer names in full.
- **Remove…** also forgets which of the computer's displays you last chose.
- Opening a new Glide from the `.dmg` after quitting the old one ran it from there and installed nothing, so the old one was
  back after a restart.
- When one Glide took over from another, at login or after an update, it could run without answering the installer, updates
  and other copies of Glide until it was restarted.
- **Allow…** for Screen Recording could take Glide off the list that it opened, so there was nothing to switch on. Glide
  stays in it now.
- Right after an update, a Mac can be reached again within a second or two. It took about ten.
- Right after an update, the window with your computers could say "Can't listen on port 7420" for up to half a minute, although
  Glide was ready again after a second. Glide now says so only if the port stays taken, and the line goes as soon as it is free.
- A folder that arrived only in part is called "(incomplete)" also when Glide is quit, restarted, updated or stopped at logout
  in the middle of a transfer.
- Uninstalling with `--purge` said that it removed the two permissions, but macOS kept them. They are removed now, or the
  uninstaller says how to do it.
- The `.pkg` can no longer be held up by a program that a user put in their own Applications folder in Glide's place.

**Windows app**

- After an installation or an update with `install.ps1`, Glide could run without a window that you could see, and opening it
  again didn't help. Now its window comes, whatever starts Glide.
- Computers that you add, rename, star or delete while a window to another computer is open stay that way. That window could
  write its older list back, and a new computer was gone. One that you unpair meanwhile stays unpaired.
- The buttons in **Settings → This computer** that copy this PC's address and key copy them. They ended Glide.
- A full-screen window that comes to a monitor with another scale fills that monitor. It became too small or too large.
- The buttons of a dialog stay in sight in a small window; only the fields above them scroll.
- **Disconnect** while Glide is still connecting is no longer ignored, and closing a window always ends its session within a
  few seconds, even if the graphics driver no longer answers.
- In a narrow window, a long name no longer pushes the bar's buttons out of view, and a long message is no longer cut off.
- The window to add a computer no longer shows a scroll bar when everything fits, and selected text can be read in the light
  look.
- Questions from the notification area open in the middle of the screen, not in its corner.
- Names with Arabic digits, or with Latin words beside Arabic or Hebrew, are no longer drawn backwards.
- `install.ps1` understands an IPv6 address without a port, and checks whether the Mac answers there.
- A screen reader reads the explanations of more buttons and fields. For buttons such as **Unpair**, **Forget** and **Open…** it
  says what they are for, Tab goes from left to right in the list of computers, and what a press opens appears at once.
  Before, a question or a form could stay invisible until the mouse was moved or a key pressed.
- The log says how a session went when you end it by closing the window, too.

**Linux**

- After an update, Glide on a Linux computer that is controlled starts again with the new version by itself, once nobody is
  connected. Before, it went on with the old one until the next login. An open Glide window says that it still runs the
  old version.
- If PipeWire stopped during a session and didn't come back, nobody could connect any more after that session ended, until
  Glide was started again.
- While a busy computer doesn't answer whether it is locked, Glide goes on with what it knew before.

### Security

- A password that clipboard sync brought from the other computer is taken off the clipboard when the session ends, when you
  turn the sync off, and when Glide quits. Before, it stayed until something else was copied.
- With passwords included in clipboard sync: when something that isn't sent takes the password's place, for example an image
  that is too large, the password goes from the other computer's clipboard, too.
- While a computer is locked, or runs a screen saver that asks for a password, a computer that controls it can no longer
  paste files copied there, even if they were copied before. A file that is on its way then still arrives, the next one
  isn't started. On Linux this needs Hyprland, GNOME or KDE Plasma.
- Text and pictures that a program copies while a computer is locked, or runs a screen saver that asks for a password, stay
  on that computer, also after it is unlocked. That goes for both computers. On Linux this needs
  Hyprland, GNOME or KDE Plasma.

## [0.9.7] - 2026-12-24

The Windows app has a new look, in every window. Controlling a PC from a Mac now has sound, a shared
clipboard, files both ways, a choice of the PC's monitors, and a mouse for games. On the Mac, Glide starts
at login again after an install or update. Computers that run Omarchy can be controlled too, as a first
preview. Protocol version 2 is unchanged. (0.9.6 was not published; its changes are part of this version.)

### Added

- Preview: Glide can share a Linux computer that runs [Omarchy](https://omarchy.org) (Arch with
  Hyprland): picture, keyboard, mouse, clipboard and sound. With several monitors, the other computer
  chooses which one it sees, if it can do that for PCs. You build and install it as a package, turn
  it on with `glide host on`, and from then on it starts when you log in. So far it has run only in a
  virtual machine with a test viewer, not yet with the Mac or Windows app.
  [How to set it up, and what doesn't work yet](docs/LINUX_HOST.md).
- Mac, controlling a PC with several monitors: choose which one you see, under **Controls → Display** or
  with ⌃⌥⇧→ and ⌃⌥⇧←. Before, it was always the main one. The Mac remembers your choice for each
  computer. If the monitor is unplugged, you get the main one until it's back. Needs this version on
  both computers.
- Mac, controlling a PC: you hear what the PC plays, and it follows when you plug in headphones on either
  computer. **Controls → Mute Sound** or ⌃⌥⇧A turns it off; the Mac remembers that. Needs this version
  on both computers.
- Mac, controlling a PC: copy on one computer and paste on the other, text and images, both ways.
  Passwords from password managers aren't sent unless you turn that on in Settings → General.
  **Controls → Clipboard Sync** turns it off. Needs this version on both computers.
- Mac, controlling a PC: a relative mouse for games and 3D programs, under **Controls → Input** or with
  ⌃⌥⇧G. The view keeps turning instead of stopping at the edge of the picture. Needs this version on
  both computers.
- Mac, controlling a PC: play/pause, next and previous on the keyboard control the PC while you use it.
  Volume and brightness stay with the Mac. Needs this version on both computers, and the
  Accessibility permission on the Mac.
- Mac, controlling a PC: send files and folders by dropping them on the session, and get the files copied on
  the PC with ⌃⌥⇧V. Both are also under **Controls → Files**. They land in the *Glide* folder in
  Downloads. A Windows PC that controls another PC can do this too, and can paste the other PC's
  copied files into any folder. Needs this version on both computers.

### Changed

- Mac, controlling a PC: the log says how a session went, for example its delays, frame rate and why it
  ended. It has no names of files, no clipboard contents and nothing you type.
- Mac, controlling a PC: ⌃⌥⇧→, ⌃⌥⇧←, ⌃⌥⇧G and ⌃⌥⇧A are session shortcuts now and are no longer sent
  to the PC.
- Windows: the computer list is a new, modern window with Glide's own look. It follows Windows'
  dark or light mode, contrast themes and "Animation effects", and stays sharp at every scale.
  - Each computer has its own button: **Connect**, **Pair**, or **Cancel** while it is connecting.
    The rest is behind the "⋯" button, or a right-click.
  - Settings, and whether this PC can be controlled, are at the bottom left.
  - All keyboard shortcuts still work. New: Ctrl+F searches and Ctrl+N adds a computer.
- Windows: Settings and This computer are one new window in the same look.
  - A change counts at once: there is no OK, Cancel or Apply any more. What you type counts when you
    press Enter or go to something else, and Esc puts it back.
  - There are six places instead of eight pages. What hardly anyone needs is under **Advanced**.
  - If a change can't be saved, Settings says so, and nothing of it stays.
  - Ctrl+Tab goes to the next place.
- Windows: pairing codes, requests, questions and error messages have the same look, with the code in
  large digits and buttons that say what they do instead of Yes and No.
  - A request from another computer can be allowed only after its window has been in front for a
    second, so nothing you were typing can allow it. Security keys already worked that way; now
    pairing, organization sessions and USB devices do too.
- Windows: the window with the other computer's screen has the new look too: its title bar, the bar at
  the top, the menus, the notes, the connection details and what it shows while connecting.
  - The bar has a button for full screen. In full screen it also has Minimize and Close.
  - The Glide menu is shorter. Stream mode, resolution, stats and latency are under **Picture**,
    sending and receiving under **Files**, and *Release keyboard* under **Input**.
    *Connections…* is called **Computers…**, like the window it opens, and *Set up…*, which opened the
    same one, is gone. Every keyboard
    shortcut is the same and is still shown beside its entry.
  - The menus of the icon beside the clock match.
- Windows, controlling a PC or a Linux computer: Ctrl+C, Ctrl+V and the other shortcuts now arrive as they
  are. Before, Ctrl arrived as the Windows key unless you turned "Ctrl as Command" off. The Glide menu also
  leaves out what only a Mac has (*Mac display mode*, *Send to Mac*), and texts no longer say "the Mac".
  Needs this version on both computers.
- Mac, controlling a PC: ⌃⌥⇧V and ⌃⌥⇧X are session shortcuts now and are no longer sent to the PC.

### Fixed

- Mac: Glide ran after an install or update with `install.sh` or `glide-setup`, but often didn't start
  again after the next restart or login, so the Mac couldn't be reached. The installer turned off its
  own entry in macOS's login items. The installers of 0.5.0 to 0.9.5 can do this. Installing this
  version puts it right: run the `install.sh` command from the [install guide](docs/INSTALL.md), or with
  Homebrew `brew upgrade` and then `glide-setup` once. You don't have to pair again.
- Mac: `install.sh` checks that macOS will start Glide at the next login, and says so if it won't. If you
  turned Glide off in System Settings, the installer leaves that as it is.
- Mac: when "Allow this computer to be controlled" is on but macOS won't start Glide at login, Glide now
  says so in its menu, its main window and Settings. If you turned Glide off in System Settings, there is
  a button to the right page. Until now it said that it starts at login.
- Mac `.pkg`: for users who were logged in during the installation, the package could turn off its own
  entry in macOS's login items in the same way. Glide then stopped right after the installation and didn't
  start at login either. The packages of 0.5.0 to 0.9.5 can do this. Installing this version's package
  over them puts it right.
- Mac: uninstalling Glide and installing the same version again no longer leaves it off at login.
- Windows viewer: closing the window right after pressing a key could hang for half a second, and the other
  computer let go of the key only when the connection ended.
- Windows: Settings and the installer said that with **Open Glide when I sign in** Glide waits in the
  notification area. They now say what happens: its window opens.
- Mac, controlling a PC: switching to full screen and back no longer stops the picture for a moment.
- Mac, controlling a PC: Caps Lock on the PC no longer ends up the opposite of the Mac's, and the keypad
  types digits even if Num Lock was off on the PC. Needs this version on both computers.
- Mac, controlling another computer: Glide now knows whether that is Windows, a Mac or Linux and names it that
  way. *Send to PC* is there only for a Windows PC. Needs this version on both computers; an older one is
  still taken for a PC unless it was saved as a Mac or uses a Mac's port.
- Windows: when an administrator prompt or the lock screen appears while you hold a key, the PC lets go of
  that key by itself, also if the other computer's message about it never arrives.
- When a PC you control shows an administrator prompt or its lock screen, the other computer now says
  which of the two it is. In 0.9.5 it only said that the PC is showing a protected screen. Needs this
  version on the PC only.
- Windows, controlling another computer: while Glide was connected, copying could hang the program you
  copied in for a second and fail with a message about the clipboard. Glide now waits until the program
  is done.
- When a PC you control is locked and shows the clock, nothing you type is sent there any more. Before,
  the first keys of a password could still arrive on the PC's normal desktop. Needs this version on the
  PC only.
- The logs no longer name the files you send or receive, only how many and how large they are. A PC's log
  no longer says which keys were still held down when a session ended. Earlier versions wrote both to the
  logs on your own computers, and for file names the privacy policy said they didn't. Nothing was uploaded.
  - To remove what is there, quit Glide and delete `~/Library/Logs/glide-host.log` and `glide-host.log.1`
    on the Mac, and `*.log` and `*.log.1` in `%LOCALAPPDATA%\Glide` on the PC.
  - Removing Glide together with its data (`--purge`, Homebrew `--zap`, Windows `-Purge`) left the older
    log file behind. Now it goes too.

### Security

- Linux: a password that came from the other computer's password manager is removed from the clipboard
  when the connection ends, if it is still there. Until now it stayed until something else was copied.
- PC, controlling a Mac: while the Mac is locked, Ctrl+Alt+Shift+V no longer gets the files that were copied
  on it before the lock. Unlock the Mac first.
- Windows and Mac, controlling another computer: the names it gives itself and its monitors are cleaned of
  control characters before Glide shows them, and cut to 128 characters. That includes computer names that
  earlier versions saved, and those that come from Tailscale.
- The host on Windows and Linux with `--test-mode` no longer logs which keys the other computer sends.

## [0.9.5] - 2026-12-23

Controlling a PC from a Mac gets its own controls: resolution, frame rate, Windows shortcuts, stats
and a bar in full screen. The Mac also says so when the PC waits for an administrator's approval or is
locked. This release fixes keys that could stay held on the PC. Protocol version 2 is unchanged.

### Added

- Mac, controlling a PC: a **Controls** menu for the session. It's a button in the window's title
  bar. In full screen, move the pointer to the middle of the top edge and a bar slides in with the
  computer's name, the delay, Controls, and buttons to leave full screen or disconnect. ⌃⌥⇧Space opens
  the menu too, also while the PC has the keyboard. The PC doesn't need an update for any of this. In
  the menu:
  - **Stream Resolution** and **Frame Rate**. They match this Mac's display unless you set a limit,
    for a slow or metered connection. Both are also in Settings → General.
  - **Send to PC**: Start menu, Task View, Switch Windows, Task Manager, Screenshot, File Explorer.
  - **Stats Overlay** (⌃⌥⇧H): frame rate, decode time, delay and bandwidth.
  - **Refresh Picture** (⌃⌥⇧R), full screen, keyboard and modifier mapping, reconnect, disconnect.
- When you control a Windows PC from a Mac and the PC shows an administrator (UAC) prompt or its lock
  screen, the Mac now says so instead of leaving a picture that has stopped. Such a screen can still
  only be answered at the PC. The picture comes back by itself afterwards, and nothing you typed in the
  meantime arrives on the PC. Needs this version on both computers.
- Windows: before **Repair firewall…** and USB sharing open an administrator prompt while the PC is
  being controlled through Glide, Glide says that someone has to be at the PC to answer it.

### Changed

- Mac, controlling a PC: in full screen, the Mac's menu bar and Dock no longer slide in over the PC's
  own top and bottom edges. The new bar has the session's controls.
- Mac, controlling a PC: the session window keeps its size when the PC's picture only changes its
  resolution, not its shape.
- Mac, controlling a PC: ⌃⌥⇧H and ⌃⌥⇧R are session shortcuts now and are no longer sent to the PC.

### Fixed

- Mac: an unattended update no longer disconnects a session in which this Mac controls another
  computer. Glide reported that session only after some other Glide window opened or closed. The
  fix protects updates made while this version or a later one is running.
- Windows: files received from the Mac with Ctrl+Alt+Shift+V or *Send Files to Viewer…* keep the
  date they were last changed, instead of getting the time they arrived. Files pasted in Windows
  Explorer already did.
- Windows: This computer no longer says that only a Windows Firewall prompt lets Glide in when
  Glide's own rule is there and just the one for reverse connect is missing.
- Windows: a key or mouse button that you let go of on the Mac no longer stays held on the PC when a
  program running as administrator is in front at that moment. Glide now checks whether it really
  came up, and repeats the release until it did.
- Windows: if Glide's screen streaming crashes while another computer controls this PC, that
  computer loses control at once. Before, its keyboard and mouse could keep working, even after you
  removed it from the paired computers.

## [0.9.4] - 2026-12-22

Copy files on the Mac and paste them straight into a folder on the PC. That needs 0.9.4 on both
computers; with an older version on either one, Ctrl+Alt+Shift+V still works as before. This release
also makes Glide's administrator prompts on Windows safer, and completes the record of file
transfers in an organization's audit log. Protocol version 2 is unchanged.

### Added

- Copy files or folders in Finder on the Mac, then press Ctrl+V in Windows Explorer (or right-click →
  Paste), and they arrive in that folder. There's nothing to set up: it uses clipboard sync and file
  transfer, which are both on by default.
  - Copying only tells the PC that files were copied. Their names are sent when you paste, and
    their contents while Explorer writes them, with Explorer's own progress window and cancel button.
  - If you cancel, the connection drops or a file changes on the Mac in the meantime, Explorer shows
    an error instead of leaving a file that looks complete.
  - Pasted files are marked as downloaded, like files received any other way, except on exFAT and
    FAT32 drives, which can't store that mark. Clipboard history doesn't keep them.
  - Empty folders are left out. Ctrl+Alt+Shift+V still saves the files to `Downloads\Glide`.

### Changed

- When both computers can paste files this way, copying files in Finder no longer puts their names
  on the PC's clipboard as text.

### Security

- Windows: **Repair firewall…**, and repairing the firewall rule for USB devices, no longer run any
  Glide code as administrator. Windows' own firewall component makes the changes, so the approval
  prompt now names Windows Firewall instead of Glide, and a program that tampered with Glide's
  folder can't use it to run as administrator.
- Windows: Glide's three programs now load the Windows libraries they are built against only from
  the Windows folder. Before, another program could plant a fake one in Glide's own folder. The
  administrator step that shares a USB device also looks up every library it asks for by name in the
  Windows folder only, and ignores environment variables set by your account.
- Two gaps remain in that USB step if Glide is installed for your account only. Before you approve
  it, a program already running as you could replace `Glide.exe` itself, or plant one of the few
  libraries that Windows' own libraries load while Glide starts. Signed releases would let you spot
  the first, but wouldn't close the second. The MSI, which installs to Program Files, isn't affected.
- Glide Cloud: the audit log now covers every file transfer. One that is cancelled, times out or
  loses its connection is recorded with the files that had gone across by then, on the Mac and on
  Windows, and each record lists only its own files. What a computer sent is recorded whether or not
  the other side confirmed it.
- Glide Cloud: very long file names, or a lot of activity in a short time, no longer make audit
  events disappear without a trace. Long names are shortened, repeated events are combined with their
  totals, and if Glide ever has to leave events out, the audit log says how many. Each computer needs
  0.9.4 for its own records.

## [0.9.3] - 2026-12-22

Fewer interruptions on both sides. Update the Mac you control for steadier sound and picture when
the frame rate changes, and the Windows viewer to keep the picture up while the video restarts.
If you connect from a Mac, its viewer now handles sleep properly. You can update one computer at
a time: protocol version 2 is unchanged.

### Added

- The Windows viewer's log (`%LOCALAPPDATA%\Glide\viewer.log`) now shows how a session went. About
  once a minute it records whether video used UDP or TCP, the frame rate, the delay and where it
  came from, lost frames and sound dropouts. When a session ends, it records the totals and
  whether you closed it, the Mac closed it, the connection was lost or something went wrong. Only
  numbers and states are logged.

### Changed

- New Glide icon and colors in the Mac and Windows apps, the menu bar, the tray and the installers.

### Fixed

- The Mac host now changes frame rate without restarting capture, avoiding a brief audio gap
  and a flash of blank video. If the encoder falls behind twice at the same size, the host
  keeps 60 fps instead of retrying the higher rate after every pause.
- The Mac viewer pauses when your Mac sleeps. It waits for the screen and network to wake
  before reconnecting, so background wakes no longer open sessions or leave a timeout on screen.
- The Mac host now limits UDP checks even when unconfirmed network addresses keep changing.
  It still checks a new address immediately when you switch networks.
- Windows viewer: the picture no longer goes black for a moment when the Mac restarts the video,
  for example to change the resolution or stream mode. The last picture stays up until the new
  video's first frame is ready. If that takes longer than two seconds, the picture dims to show
  it isn't live.

## [0.9.2] - 2026-12-22

A fix release for the Mac host. The Windows viewer has no changes you'd notice, and protocol
version 2 is unchanged.

### Fixed

- On a network that loses a few percent of packets at random, such as weak Wi-Fi, the Mac host
  no longer slowly lowers the video bitrate over UDP. It now lowers it only when the loss shows
  real congestion, so the picture stays sharp while lost packets are resent.
- The Mac host no longer wakes thousands of times a second while it resends a large lost frame
  over UDP, and its memory no longer grows slowly while a new network address it hasn't confirmed
  keeps sending to it.

## [0.9.1] - 2026-12-20

Protocol version 2 is unchanged.

### Changed

- A 4K Mac stays at full resolution when its video encoder can't keep up with 120 fps: the host
  now drops to 60 fps first, and lowers the resolution only if 60 fps still can't keep up. Text
  stays sharp instead of the picture going soft at 2560 px.

## [0.9.0] - 2026-12-19

Protocol version 2 is unchanged. UDP video is negotiated as a new capability, so a 0.9 Mac and a
0.8 viewer (or the other way round) still work together, with video over TCP.

### Added

- Video over UDP, automatically: on direct connections (LAN or Tailscale), the Mac host and the
  Windows viewer now send video over encrypted UDP instead of TCP. On a link that loses packets,
  one lost packet no longer holds up every frame behind it: only what's missing is sent again, and
  the host lowers the bitrate when the network congests. Nothing to set up. If UDP doesn't get
  through (a firewall or VPN that blocks it), video stays on or goes back to TCP by itself, and the
  host tries UDP again later. Glide Cloud relayed sessions stay on TCP. The host uses its TCP port
  (7420) for UDP too, so a firewall between the PC and the Mac must also allow UDP 7420. The Mac's
  status menu and the viewer's stats overlay show "UDP" or "TCP". To keep video on TCP, set
  `"udp": {"enabled": false}` in the Mac's `host.json` (or `GLIDE_UDP=0`), or start the viewer
  with `--no-udp` (or `"udp_video": false`).

### Fixed

- Windows viewer: when a Mac accepts the connection but never answers (often a firewall on the
  Mac), the error now says so instead of "Resource temporarily unavailable".
- Mac host: hybrid mode (the default) now lowers the capture size while the encoder can't keep up
  with motion, as fast mode already did. At 4K it used to fall to about 70 of 120 fps with a
  28 ms encode during motion. The native size comes back once the screen is still, so text stays
  crisp. A host that keeps falling behind now waits longer before going back to the native size,
  instead of staying at the lower size for the rest of the session.

## [0.8.8] - 2026-12-18

Protocol version 2 is unchanged.

### Fixed

- Windows installer (`install.ps1`): detect live direct and Glide Cloud relayed sessions via a new
  `Glide.exe --sessions` IPC query (falling back to TCP/process checks for older releases), and
  check for live sessions on `-Uninstall` as well as updates.
- Mac installers (`install.sh`, `glide-uninstall`, `.pkg` postinstall and the Homebrew cask):
  detect live Glide Cloud relayed sessions (not just direct TCP port 7420 connections) via a new
  `sessions` control-socket query, with fallback to TCP/`viewer-sessions` for older releases, and
  check for live sessions on uninstall as well as upgrade.

## [0.8.7] - 2026-12-18

Protocol version 2 is unchanged.

### Fixed

- Windows USB redirection: the usbipd firewall check now refuses to attach (and warns on shared
  devices, with Repair falling back to blocking everything) whenever another active network adapter
  on the PC overlaps the WSL-exempt subnet, whether WSL is running or stopped, and rejects any
  exempt range wider than `/16`.
- Mac host: SSH agent forwarding now tells a client that exited (Ctrl-C or full close) apart from
  a half-close (`shutdown(SHUT_WR)`), closing the channel at once so the PC cancels any open
  confirmation dialog; half-closed connections also close when their request times out instead of
  holding a channel slot indefinitely.

## [0.8.6] - 2026-12-17

Protocol version 2 is unchanged.

### Added

- Windows, experimental and off by default: **USB devices for the Mac** (the PC's half). With
  Settings → Advanced → *Let the Mac use USB devices plugged into this PC* on, a Mac host that
  offers it gets a *USB devices on <Mac>* submenu in the Glide menu: security keys and smart cards
  first, everything else under *Show all devices*. Attaching a device asks once per session, and
  the first time one UAC prompt adds a Windows Firewall rule that keeps usbipd-win local, then
  shares the device. The connection bar and title show a plug while devices are attached; ending
  the session gives them back to Windows. Needs [usbipd-win](https://github.com/dorssel/usbipd-win)
  (Glide offers to install it with winget) and a Mac host that supports it (not released yet).
  The Microsoft Store version can't run the setup step, and Glide Cloud sessions don't offer it.
- Mac, experimental and off by default: **USB devices from the PC** (the Mac's half). Settings →
  Sharing → *USB devices* has *Let the PC share USB devices* and *Keyboards and pointers* (off
  unless turned on), and shows whether this Mac can present them. It can't yet in any build: the
  virtual USB controller needs an entitlement Apple hasn't granted Glide, so Settings says "needs
  Apple's approval" and no PC is offered the feature. Organizations can turn it off with the
  `DisableUSBRedirection` preference (in the MDM templates; `tools/fill-mdm-profiles.sh --disable-usb`).
- Windows, managed PCs: the `DisableUSBRedirection` and `USBAllowedDevices` policies (ADMX
  included) turn USB devices for the Mac off, or limit them to listed `VID` or `VID:PID` devices.

### Changed

- Mac, SSH agent forwarding: the log (Glide → Open Log) now has a line for each agent request
  when its reply arrives or it fails: the request type, the outcome (success, agent failure,
  channel closed or timeout) and how long it took, plus the key's SHA256 hash and the
  signature flags for a signature, at most 20 lines a second per connection. Never keys, the data
  signed or signatures.

### Fixed

- Mac, SSH agent forwarding: a client that sends its request and then closes its writing side
  (`socat`, `nc -N` and similar scripts) now gets the PC's reply before the connection closes.
  It used to be cut off with nothing, and the log said the channel was closed by the client.
- Windows, USB devices for the Mac: the viewer now counts a transfer the Mac cancelled until
  usbipd-win actually frees its buffer, so a host can't run usbipd's memory up by cancelling
  transfers: at most 16 MiB per device even if usbipd loses a race inside it (protocol §8.5
  rule 7). The firewall check notices a third-party firewall, a rule for
  another usbipd and a rule Windows can't fully read, and Glide warns at start and in Settings
  when a shared device has no rule, with **Repair** and **Stop sharing** (only **Stop sharing**
  when Windows Firewall is off or another firewall is in charge). A rule that blocks WSL too no
  longer counts as unprotected: the menu says WSL can't reach usbipd until you Repair. The setup step checks
  usbipd's whole folder, runs it with a clean environment and refuses a device swapped during the
  UAC prompt; each failure has its own message. Reconnecting after a dropped connection reattaches
  devices, but not after you disconnected; the WSL choice is remembered.
- Mac, USB devices from the PC: the host counts a transfer it cancelled the same way, until
  usbipd-win frees it, so it keeps within the viewer's limits itself and the viewer never has to
  hold its requests back (protocol §8.5 rule 7).
- Microsoft Store version: a startup task no longer turns *Open Glide when I sign in* back on
  after you turned it off in Glide, and a release candidate and its release get different package
  versions, so the release installs over the RC.

### Security

- Windows: Repair in *This computer* (Windows Firewall) no longer writes Glide's log file while
  it runs as administrator. A program in your own account could have pointed that file somewhere
  else and had it changed with administrator rights. Glide's log still says how Repair went, and
  which firewall rules it found before and after, written without administrator rights.
- Windows, USB devices for the Mac: with *Keep WSL working*, the USB devices menu now says when a
  device is shared and WSL isn't running but its network can still reach usbipd, and offers
  **Repair**. While WSL is
  stopped, another computer on a network that uses the same addresses could reach usbipd.
  Attaching still works; *Block everything* avoids this.

## [0.8.5] - 2026-12-15

Protocol version 2 is unchanged.

### Added

- Mac, experimental and off by default: **SSH agent forwarding from the PC**. With Settings →
  Sharing → *Let a connected PC lend its security keys (SSH)* on, and the PC's user turning it on
  for the session, `ssh` and `git` on the Mac can sign with the keys of the PC's SSH agent (for
  example a YubiKey plugged into the PC); the PC asks you to confirm what gets signed. The agent socket,
  `~/Library/Application Support/Glide/agent/agent.sock` (with an `agent.pid` beside it), exists
  only while it's on; `glide-host --agent-socket-path` prints its path. Glide never
  changes `SSH_AUTH_SOCK`: *Copy Setup Lines* in Settings (or `glide-host --ssh-agent-setup`)
  gives the `export SSH_AUTH_SOCK=…` line and a `~/.ssh/config` block that uses Glide's agent only
  while a session forwards it, so your usual agent (1Password, ssh-agent) stays the default. Needs
  the Windows viewer's side (below) as well: nothing is forwarded unless both switches are on.
  Glide Cloud sessions keep it off for now, until Glide Cloud records security-key use in the
  session's audit log.
- Windows viewer, experimental and off by default: SSH agent forwarding, so `ssh` and git
  signing on the Mac can use the keys in the PC's SSH agent (the Windows OpenSSH Authentication
  Agent), including a YubiKey's `-sk` keys (`docs/SECURITY_KEYS.md`). It needs
  `"security_keys": true` in the PC's `%APPDATA%\Glide\config.json` and a Mac host that offers it
  (above; not in Glide Cloud sessions yet). Once both are there, the Glide
  menu shows **Use this PC's security keys on <Mac>**, off at the start of every session. While
  it is on, the connection bar and the window title show a key, and every signature first asks in
  a Windows dialog that names the Mac as you saved it, what is being signed and, for an SSH
  login, the server's host key as the agent verified it. **Allow once**, **Allow for 5 minutes**
  (not offered when the server can't be verified) or **Deny** (the default; Esc or 60 s without
  an answer also deny); each allowed signature shows a toast. Adding, removing or locking keys from the
  Mac is refused. More than 10 prompts a minute or three denials in a row turn it off for the
  session.

## [0.8.4] - 2026-12-14

Protocol version 2 is unchanged.

### Added

- Groundwork for forwarding security keys (such as a YubiKey) from the PC to the Mac
  (`docs/SECURITY_KEYS.md`). Nothing uses it yet. Both new settings are off by default:
  `"securityKeys": {"enabled": false}` in the Mac's `host.json` (no Settings switch yet), and
  `"security_keys": false` in the PC's `%APPDATA%\Glide\config.json`, where it shows up the next
  time Glide saves that file.

### Changed

- Mac: **Make it the main display** (virtual display, "Add an extra virtual display") now applies
  from the next connection, like the physical-display choice, so a connected session's windows
  don't jump between displays when you change it. While either choice differs from the connected
  session's, the menu bar and Settings say "Applies from the next connection".
- Installers: `install.sh` and `install.ps1` check for a live session before they restart Glide
  for an update. Run in a terminal, they say who is connected and ask "Upgrading now disconnects
  this session. Continue?". Unattended (`--yes` / `-Yes`) they refuse with an error unless the
  new `--force` / `-Force` is also given. Before, `install.ps1 -Yes` ended a Mac's session with
  the PC without warning (#98). `install.ps1` run as a file (`.\install.ps1`, `powershell -File`)
  now ends with exit code 1 when it stops on an error.

### Fixed

- Mac: messages from the viewer side of Glide (connecting, retries, connected, cloud sign-in) are
  now written to `glide-host.log` as they happen, with timestamps and tagged `viewer:`, instead of
  all at once, without timestamps, when Glide quits. Run from Terminal, those status lines now go to
  stderr (with timestamps) rather than stdout.
- Windows: `install.ps1` no longer rewrites `%APPDATA%\Glide\config.json` when its settings
  didn't change, and keeps the file's line endings when it does (it used to turn LF into CRLF).
- Windows: a Mac display without a name is now called **Display 2** (its place in the list) in
  the connection bar, the **Display** menu and the toasts when the display changes. The
  connection bar used to show an empty gap (`mac ·  (1/2)`).
- Windows: shortening a long Mac display name in the connection bar no longer splits an accented
  letter from its accent, or an emoji or flag in half.
- Windows: **Copy address** in **This computer** now works when the host listens on specific
  addresses; it copies the first address a Mac can reach.
- Windows host: **This computer** keeps showing the host's status when it listens on many
  specific addresses; the list is shortened with "…" instead of the status going missing.
- Windows host: the log no longer repeats "B-frame count 0 not supported" for every session on
  PCs with an NVIDIA encoder; it is noted once.
- Windows: when several Glide processes on a managed PC enroll it with Glide Cloud for the first
  time at the same moment, the PC now enrolls once. Before, each could enroll, and the PC could
  keep a device token Glide Cloud had already replaced.

## [0.8.3] - 2026-12-14

### Changed

- **Mac host: Jump Desktop–style display management.** Glide no longer mirrors or rearranges
  your Mac's physical displays, and **Automatic** leaves physical display resolutions untouched.
  When any physical display is attached (built-in or external), Glide streams your physical
  display(s) directly so you can pick and switch displays without screen flashes or windows
  jumping between screens. A virtual display is created automatically only when the Mac is
  headless (no physical displays online, such as a closed-lid MacBook with no external monitor)
  or when you opt in to an extra virtual display (`extend`). Existing `host.json` files with
  `"whenMonitorAttached": "mirror"` are treated as `"stream"`. Opt-in resolution switching
  (**Crisp**, **Retina**, **Smooth**) restores the display's own mode on disconnect or when
  switching back to **Automatic** (`docs/DISPLAY_MANAGEMENT.md`).
- **Windows viewer: Display picker and connection bar.** When the Mac has two or more displays,
  the connection bar now shows which display you are viewing (for example
  `mac · DELL U2723QE (1/2)`). **Display** is now the first submenu in the Glide menu (and
  available in the title-bar system menu) with clickable **Next display** and **Previous
  display** items, and **Mac display mode** clearly labels **Automatic** as keeping the Mac's
  resolution and **Crisp** / **Retina** / **Smooth** as opt-in resolution switches.
- **Mac viewer: session status card and keyboard-released pill.** Connecting, reconnecting and
  stopped sessions now show a frosted-glass status card with a spinner, live retry countdown and
  **Reconnect** / **Cancel** / **Back to Computers** buttons. Reconnecting keeps the last video
  frame dimmed under the card instead of flashing black, and releasing the keyboard (`⌃⌥⇧K`)
  shows a notch-safe clickable pill to resume.
- **Windows: This computer polish and session panel hairlines.** The **This computer** window
  now lists paired Macs in a structured table (**Mac**, **Paired**, **Key**), adds **Copy
  address** and **Copy key** buttons with brief "Copied" feedback, and adds subtle DPI-scaled
  hairline borders to the Windows connection bar, HUD, status overlay and toasts.

### Fixed

- **Mac host: lid close and lid open during a session.** Closing a MacBook lid now waits 1.8 s
  before creating a headless virtual display and discards it if a physical display returns while
  it is being created. Opening the lid mid-session now cleanly removes the headless virtual
  display and returns capture to the physical display instead of leaving a phantom virtual
  display or mirroring it.
- **Windows:** the **This computer** window now shows the Glide icon in its title bar and
  taskbar button, and remaining pre-0.8 "Glide Host" / "Control a Windows PC" wording in pairing
  instructions, connection errors and managed-session prompts now refers to Glide.
- Mac host: changing **With a physical display attached** from "Add an extra virtual display" to
  "Use physical displays" during a session no longer removes the connected viewer's virtual
  display at the next display change; like the Settings note says, the choice applies from the
  next connection (in both directions).
- Mac host: picking Automatic (or Don't Change) mid-session no longer undoes a display mode you
  changed by hand during the session; your mode is kept until disconnect. An explicit Crisp,
  Retina or Smooth still switches again.
- Docs: the virtual display is removed 0.5 s after a physical display comes back (lid opened,
  monitor plugged in), not "at once".

## [0.8.2] - 2026-12-13

### Changed

- The Mac and Windows computer pickers put search, **Add Computer** and **Connect** up front.
  **More** holds Edit, Duplicate, Unpair and Remove. The footer shows this computer’s sharing
  status and opens its settings. On Windows you can also resize the list and refresh discovery.
- A saved computer and a Tailscale result with the same address and port now share one row.
  Your saved name, favorite, pairing and history stay together, even when searching by the
  discovered IP address. An online device may still need Glide setup.

### Fixed

- Windows could quit while opening the computer list when remote control and launch at sign-in
  were off. Glide now opens the requested window before checking whether it can exit.
- Glide Cloud on Windows: two Glide windows changing the organization sign-in or settings at
  the same time could undo each other's change. Changes to the saved enrollment now take turns
  across every Glide process.

### Security

- Glide Cloud: a managed Mac or PC now proves it holds its device key every time it enrolls
  (`POST /v1/enroll/challenge`, then a key proof on `/v1/enroll`). This lets the service refuse
  to re-enroll a known device for someone who only has an enrollment token and the device's
  public key. A refused proof is tried once more with a fresh challenge. If the service still
  asks for a proof Glide did not send (`proof_required`), Glide stops and says to update it
  instead of retrying.
- Glide Cloud sign-in: pressing **Cancel** just as the browser approval arrived could close the
  window and still leave you signed in. Now either the Cancel wins, and the token the service
  just issued is revoked, or the sign-in completes and Glide says so. Mac and Windows.
- Glide Cloud on Windows: the Glide app's reverse-connect listener now follows the organization's
  LAN setting (and `DisableLANMode`) from the settings its windows last received, and stops
  listening within seconds when the organization turns LAN mode off. Before, a PC with a paired
  Mac could keep listening while the organization had LAN mode off or not yet known.
- Glide Cloud on Windows: cached organization settings count only from a saved enrollment with
  valid device credentials or a revocation record for the same CloudURL. A damaged or
  credential-less record can no longer turn LAN mode on for `--bench` or the host at startup.
- Releases are published only from the two signing jobs' artifacts, and only when they hold
  exactly the five expected packages of the tagged version.

## [0.8.1] - 2026-12-12

### Changed

- Windows: **a Mac that calls this PC (reverse connect) no longer opens a window by itself.** Glide
  checks that it is the paired Mac and shows a notification, "*Studio* wants to connect"; click it
  to open that computer's window. A computer is asked about at most once every 5 minutes, unless
  you open its window. To open without asking, as 0.8.0 did, turn on **Open automatically when this
  computer calls** for that computer (Edit…, under **Let the Mac send its screen to this PC**).
- Windows: reverse connect is turned off once for your saved computers that have the Mac's
  address. Glide 0.7 turned it on for every computer by default, and 0.8.0 then opened a session
  window with the Mac's audio whenever that Mac called, for example at every sign-in. Turn it back
  on in Edit… for a computer that needs it. A computer without an address, which only waits for
  its Mac, keeps it. `install.ps1 -Reverse` keeps the choice it makes.

### Fixed

- Windows: **Open Glide when I sign in** wasn't read back from `config.json`, so Glide decided it
  again at every start, and the file could hold the setting twice.

## [0.8.0] - 2026-12-12

One app on each computer: `Glide.app` on the Mac and `Glide.exe` on Windows replace the separate
viewer and host programs.

### Added

- **One Glide app on the Mac.** `Glide.app` replaces Glide Host and Glide Viewer: it opens to your
  list of computers, and sessions open as windows of the same app, several at once (connecting to
  a computer that already has a window brings it forward). Settings has a new **This Computer**
  page with the switch **Allow this computer to be controlled**, the host's status, permissions,
  addresses, Tailscale, paired viewers and **Pair New Viewer…**.
- `glide-host --allow-control on|off|status` sets or shows the switch from Terminal.
- **Glide.exe**, one Windows app with one notification-area icon. Its window lists your
  computers (saved ones and your Tailscale devices) with Connect, Add, Edit, Remove and Unpair.
  Each connection opens in a window of its own. Starting Glide again brings the open window
  forward instead of starting a second copy.
- Windows viewer: **Stream resolution** (Glide menu, and Settings → Picture): Match window (the
  default), Up to 2560 wide or Up to 1920 wide. A cap keeps a Mac from encoding a full 4K stream
  for a big window, for lower latency; the picture keeps the window's shape.
- **This computer** (a button in the Glide window, and in the tray menu): one switch, **Allow
  this computer to be controlled**, lets a paired Mac control this PC. While it is on, Glide
  runs the host in the background (restarting it if it stops) and starts at sign-in. The page
  also shows the host's status and paired Macs (with Remove), **Pair New Mac** with a countdown,
  and a Windows Firewall check with **Repair** (one administrator prompt). The switch is off on
  a new install. When Glide starts with the switch on, or the switch is turned on, it checks
  Windows Firewall and shows a notification if your Mac can't get in.
- Pairing requests from a Mac now appear in Glide's own prompt, wherever the host runs.
- Group Policy and MSI: `AllowControl` (ADMX "Allow this computer to be controlled", MSI
  `ALLOWCONTROL=1|0`) turns the switch on or off for every user and greys it out. MSI
  `REVERSECONNECT=1` adds the firewall rule for reverse connect (TCP 7420); an upgrade from the
  0.7 MSI, which always had that rule, keeps it.

### Changed

- Letting other computers control the Mac is now the **Allow this computer to be controlled**
  switch. It is off on a new install: nothing listens, no permission is asked for and Glide doesn't
  start at login. Turning it on asks for Screen Recording and Accessibility, starts Glide at login
  and keeps it in the menu bar when its windows are closed; turning it off stops hosting at once
  and removes the login item. The menu-bar icon shows only while it is on. Pairing a new viewer
  needs it on. The `.pkg` turns it on (and locks it) for every user.
- **Upgrading from 0.7 or earlier** keeps the Mac controllable when it was set up as a host (it
  had `host.json`, or Glide started at login). The DMG's in-app update, `install.sh`, the `.pkg`
  and `brew upgrade glide-host` replace `Glide Host.app` with `Glide.app` in the same folder,
  point an existing LaunchAgent at it, and move `Glide Viewer.app` to the Trash. The bundle id,
  ports, settings, keys, pairings and privacy grants stay the same.
- Mac release files are now `Glide-<version>-macos-arm64.{zip,dmg,pkg}`; the Homebrew cask is
  still `glide-host` and installs `Glide.app`.
- Reverse connect (the Mac dialing the PC) moved to **Settings → Advanced**. The Mac's viewer
  settings (key mapping, full screen, Tailscale, shortcuts, sign-in) are under **General**.
- **Quit Glide** while the Mac may be controlled asks first, then stops Glide until the next
  login (it was *Quit Until Next Login*).
- `install.sh` and `glide-setup` ask before updating while Glide has a session open (and change
  nothing without an answer), no longer stop a Glide you opened yourself, and never replace or
  delete another app that happens to be called `Glide.app`.
- Updating from 0.7 keeps your settings, keys, ports and pairings. The switch is turned on for
  you if Glide Host started at sign-in or had paired Macs. Glide then replaces 0.7's sign-in
  entries ("Glide Viewer", the Glide Host Startup shortcut) with one, **Glide**, that exists only
  while the switch or **Open Glide when I sign in** is on. It also replaces the "Glide Viewer",
  "Glide Host" and "Glide Host - Pair New Mac" Start menu entries with one **Glide** entry.
- Windows Firewall: one rule, **Glide**, for `Glide.exe` on TCP 7421. The 7420 rule is added
  only for computers that use reverse connect, where the Mac connects to this PC. The firewall
  repair removes 0.7's rules for the programs in Glide's folder. `install.ps1 -Yes` adds no
  rules; it now warns when `Glide.exe` has none and says how to add one.
- Reverse connect (the Mac connects to this PC) is now off for computers you add; computers you
  already saved keep their setting. `install.ps1 -Reverse` turns it on.
- The Windows download is now `Glide-<version>-windows-x64.zip` (it was
  `Glide-Viewer-<version>-windows-x64.zip`). The MSI keeps its name and installs `Glide.exe`
  with one Start menu entry. `HOSTAUTOSTART=1` now turns the switch on for every user who
  hasn't chosen. `AUTOSTART=1` opens Glide at sign-in.
- `glide-client.exe` and `glide-host.exe` remain only as small programs that start `Glide.exe`,
  so 0.7 shortcuts and scripts keep working. They will be removed in a later release.
- Mac host: lower stream latency at 4K. The encoder now works on two frames at once, so at
  3840×2160 a frame is ready to send about 7 ms sooner (capture → encoded p50 24 ms instead of
  31 ms) and moving content keeps up with 60 fps instead of about 44. The host's frame-rate cap
  is now 120 fps (still capped by the viewer's refresh rate and `--fps` / `GLIDE_FPS`), so
  1080p and 1440p streams run at up to 120 fps. In fast mode, when the encoder can't keep up at
  the native size (4K at 120 fps), the host captures at 2560 px wide while the screen keeps
  moving and returns to the native size once it is still. Sharp and hybrid modes keep the
  native size. `GLIDE_INFLIGHT=1` and `GLIDE_ADAPTIVE_WIDTH=0` restore the old behavior.

### Removed

- `Glide Viewer.app` and the `Glide-Host-*` / `Glide-Viewer-*` Mac downloads. The `glide-viewer`
  and `glide-host` commands still work: both are links inside `Glide.app`. `glide-viewer HOST`
  opens the session in Glide (starting it if needed) instead of in the terminal, so the terminal
  never hosts or holds Glide's permissions.
- The viewer's first-run setup window and Glide Host's own setup window and tray icon: the
  Glide window and This computer do their jobs.

### Fixed

- Windows: reverse connect (the Mac connects to this PC) works with the new app. While Glide runs,
  with its window open or only its notification-area icon, it listens on TCP 7420 for the saved
  computers that use reverse connect, and a paired Mac that connects opens that computer's window.
  Before, nothing listened until you opened that computer yourself. If another program holds the
  port, a notification says so.
- Windows: `Glide.exe --version` (and the logs) now say "Glide <version> (<commit>), protocol v2"
  instead of "glide-client …", and test builds from CI record the commit they were built from.
- Windows: the documentation and `install.ps1 -Yes` no longer suggest that Windows stays quiet
  when Glide listens in the background. Without a firewall rule, a Windows Security prompt can
  appear as soon as control of this PC starts; choosing Allow needs administrator rights, and
  otherwise Windows blocks Glide until Glide → This computer → **Repair** fixes it.
- Windows viewer: the Mac is asked for the size of the viewer window, not of the whole monitor it
  is on. A window on a 4K monitor no longer makes the Mac render and encode a 3840×2160 desktop
  unless the window is that big (maximized or fullscreen). A new size is sent once a resize has
  settled, never during the drag, because the Mac rebuilds its virtual display for each one.
- Windows: **Repair** in This computer always adds Glide's own firewall rules ("Glide" on TCP 7421,
  and "Glide (reverse connect)" on TCP 7420 when reverse connect is used) for the current
  `Glide.exe`. Before, it added nothing when a rule from a Windows Firewall prompt already let
  Glide in; such a rule covers only one network type and changes if a later prompt is answered
  differently. This computer now offers Repair in that case, and the repair logs every rule it
  removes, disables and adds, and its result, to `app.log`.
- Mac host: a display change (for example a monitor leaving the mirror) no longer leaves
  seconds of video queued for a slow link. The host stops encoding while the link is backed up,
  measured by how long sent data waits rather than by a fixed 6 MiB, drops queued frames that a
  newer keyframe or a restart makes stale, answers a keyframe request with the keyframe already
  on its way instead of another one, and skips the re-capture (and its full keyframe) when the
  captured display didn't change. With a link held to 20 Mbps, frame delay after three
  re-captures fell from 1.3 s (up to 2.8 s) to 0.17 s (up to 0.5 s).
- Windows: install.ps1 no longer warns that Windows Firewall blocks Glide Host when the only
  Block rule is the UDP one Windows leaves behind after a cancelled prompt; Glide uses TCP only.
- Windows: the exes' version information (description, product name and version) is stored under
  the resource ID Windows looks for, so Properties → Details and other tools can find it.
- The privacy policy now separates direct and managed (Glide Cloud) sessions, says which Glide
  Cloud parts are still being built, says how Tailscale relays and Cloudflare fit in, lists each
  Windows Firewall change exactly, and says that removing only the `EnrollmentToken` doesn't turn
  managed mode off. The uninstall steps now cover each app's keys, enrollment and old logs (and
  say that deleting the shared settings folder removes both apps' state), remove firewall rules by
  program path (so an MSI copy keeps its rules), and give the standalone Mac viewer its own steps.

## [0.7.2] - 2026-12-12

Windows: no console windows and no PowerShell. Protocol version 2 is unchanged.

### Added

- `glide-host.exe --firewall-status` and `glide-client.exe --firewall-status` print what the setup
  window's Windows Firewall check finds, without changing anything.
- A [privacy policy](docs/PRIVACY.md) (what Glide sends over the network, to whom, and the system
  changes it makes) and a [code signing policy](docs/CODE_SIGNING.md) (how Windows releases are
  built, signed and approved). Release notes link both. [INSTALL.md](docs/INSTALL.md#6-uninstall)
  now covers uninstalling Glide Host on Windows, Glide Viewer.app and leftover firewall rules.

### Changed

- `glide-host.exe` now describes itself as "Glide remote desktop host" in its file properties
  (Properties → Details), with its own file name, instead of repeating the viewer's.
- Checking and repairing Windows Firewall in the setup windows of the viewer and Glide Host no
  longer runs PowerShell. Glide reads the rules itself, and **Repair firewall…** / **Allow in
  Windows Firewall** asks for administrator approval once, for Glide rather than for
  "Windows PowerShell". The changes it makes are the same as before.
- Glide Host's firewall check now says so when Windows Security is set to block all incoming
  connections, which no rule can get past.
- Run from a terminal, the Windows viewer and Glide Host print there but don't hold the prompt:
  use `start /wait` (cmd) or `Start-Process -Wait -NoNewWindow` (PowerShell) to type Glide Host's
  console commands. Ctrl+C at the prompt no longer closes them.

### Fixed

- The Windows viewer and Glide Host no longer open a console window, not even for a moment, when
  started from Explorer, the Start menu, a Startup shortcut, at sign-in or by the viewer: only the
  window or tray icon appears. Their messages go to `%LOCALAPPDATA%\Glide\viewer.log` and
  `host.log`.

## [0.7.1] - 2026-12-12

Windows fixes for controlling a PC from a Mac and for opening the viewer. Protocol version 2 is
unchanged.

### Changed

- Opening the Windows viewer from the Start menu or a shortcut no longer connects to the Mac by
  itself. It opens Connections so you pick the computer to control, then connects to that one.
  A host on the command line still connects right away, and `"connect_on_open": true` in
  `config.json` brings back the old behavior.

### Fixed

- Glide Host on Windows no longer leaves a terminal window open when started from the Start
  menu, a Startup shortcut or the viewer: only its tray icon stays. It now logs to
  `%LOCALAPPDATA%\Glide\host.log`.
- Updating Glide on Windows with `install.ps1` starts Glide Host again if it was running, so a
  paired Mac can still connect after the update.
- Controlling a Windows PC with HDR turned on shows correct colors. The colors used to look
  wrong; windows and text now look as they do on the PC itself, and HDR video and games are
  shown as well as an SDR stream allows.

## [0.7.0] - 2026-12-12

Set up control of a Windows PC from a Mac without a terminal. Protocol version 2 is unchanged.

### Added

- Windows checks Glide Host’s inbound firewall rules at startup. From the tray, open
  **Set up Glide Host** to check the listening port, address and pairing status, manage
  sign-in startup, or repair a Windows prompt block with administrator approval.
  Glide Viewer can also start the host from **Set up control of this PC**.
- On the Mac, choose **Control a Windows PC** from Glide Host’s menu. Connections shows
  Tailscale availability and pairing guidance. **Test Connection** checks the selected
  PC’s TCP port without opening a desktop session.

## [0.6.1] - 2026-12-12

Mac host fixes: Tailscale is detected when Glide Host starts at login, and the sharp (4:4:4)
layer recovers on its own after repeated failures. Protocol version 2 (unchanged).

### Fixed

- Mac host: with the standalone Tailscale app, Glide Host started at login now detects
  Tailscale. It used to report "Not started" and fall back to LAN addresses, so Tailscale peer
  discovery and `--tailscale-only` didn't work. The log now also says why Tailscale counts as
  not running.
- Mac host: after the sharp (4:4:4) layer turns itself off because it keeps failing, the host
  tries it again after 5 minutes instead of staying in the softer base-only mode until the next
  reconnect or display change.
- Mac host: while only small areas keep changing (a clock, a progress bar), the screen is
  re-sharpened at most every 3 seconds, as intended, so those full-quality frames don't keep
  delaying normal ones.
- Mac host: the stream's settings now always reach the viewer before any cursor update.

## [0.6.0] - 2026-12-12

Faster ways to find a computer in the Windows viewer and more reliable Mac video after
sleep, network stalls and reconnects. Protocol version 2 is unchanged.

### Added

- Windows Connections now matches multiple search words across fields. Try a group and part of
  an address, a Tailscale peer and tailnet, or an organization and host tag. The result count
  updates as you type.
- Mark a saved connection as a favorite directly from the list. Choose **Favorites only** to
  narrow the list, or **Clear** to reset both filters. Favorites also come first in the tray.

### Fixed

- Windows viewer: duplicating a connection with a long name now leaves room for the copy
  number so you can edit and save it.
- Mac host: after sleep/wake broke the 4:4:4 sharp-layer encoder, the host no longer takes a
  full-screen screenshot every 250 ms forever. It backs off, rebuilds the encoder, and after
  repeated failures streams without the sharp layer until capture restarts. A base encoder that
  stopped working is rebuilt at once instead of after about 20 failed frames.
- Mac host: a long network stall no longer builds an unbounded list of screen changes (the next
  frame is sent in full instead), changes during a sharp frame are no longer lost when many
  frames arrive meanwhile, and the stream's video settings go to the viewer only once capture has
  actually started.
- Mac viewer: frames still decoding when a session ends are no longer shown, a bad set of stream
  parameters no longer leaves the old decoder decoding incompatible frames, and a frame the
  display layer keeps rejecting is retried a few times instead of forever.

## [0.5.1] - 2026-12-10

Windows viewer and host reliability fixes, exact colors for 10-bit and 4:4:4 streams, and
verification codes kept out of Windows logs. Protocol version 2 (unchanged).

### Changed

- The Windows host and viewer now use the `windows` 0.101.0 API bindings.
- The Windows tray menu offers Send Files and Send Folder, and both menus enable them only while
  connected to a host that accepts files.

### Fixed

- The Windows viewer no longer builds up seconds of video lag or memory when decoding falls
  behind: it drops the stale frames, logs it, and asks the host for a fresh keyframe (at most
  once a second).
- Managed (cloud) Windows sessions refuse to connect when the service doesn't confirm which host
  the session is for, and tolerate empty fields in service responses.
- The Windows viewer handles invalid video and audio buffers, GPU query failures, and oversized
  text overlays safely. A resize that loses the render target no longer adds a frame-latency wait
  to each attempt to present a frame.
- Keys and mouse buttons held from a viewer are no longer left pressed on the Mac when the host
  quits, restarts, updates or hands off to another copy: the host lets go of them (and turns off
  Caps Lock it turned on) before it exits and when a session ends. Ordinary keys are released
  before modifiers.
- Windows host: releases the PC refused while a UAC prompt or the lock screen was up keep being
  retried for their full 10 minutes when a second session ends during the retry, and are handed to
  the retry in every case. A capture output reported with no size no longer stops input.
- Windows hosts reuse encoder output buffers during streaming and release oversized cursor
  buffers when the pointer gets smaller. Capture now handles texture resizes and encoder format
  changes, and avoids overwriting frames when an encoder returns extra or out-of-order output.
- The Windows viewer shows exact grays and colors for 10-bit and 4:4:4 streams (P010, Y410,
  Y416) instead of a faint green tint. Present-to-screen latency in the HUD stays accurate after a
  display mode, refresh-rate or monitor change. When the sharp (4:4:4) layer's decoder can't be
  created, the viewer retries with a growing delay instead of on every frame, and the HUD keeps
  showing the working base decoder.
- When the Windows viewer's sharp (4:4:4) decoder keeps failing to decode, it retries with the same
  growing delay instead of rebuilding the decoder on every frame. The base picture keeps playing
  meanwhile, and the sharp picture returns on its own once decoding works again.

### Security

- The Windows viewer no longer writes a sign-in verification URL's code to its log when it refuses
  to open that URL; only the URL's origin is logged. Close reasons sent by the cloud service or
  relay are stripped of control characters and shortened before they are logged or shown.

## [0.5.0] - 2026-12-07

Tailscale-first connections, managed mode for organizations (preview), installers for IT
deployment, and a security and reliability pass on both platforms. Protocol version 2
(unchanged): the additions (keyboard geometry, clipboard privacy) are negotiated with capability
bits, so 0.4.0 viewers and hosts still pair and connect. macOS asks for Screen Recording and
Accessibility once more because the Mac bundle id changed (see Changed).

### Added

- **Tailscale-first connections (optional).** When Tailscale is installed and signed in, the Mac
  and Windows hosts show their Tailscale name and IP first, the viewers list the other side's
  computers from your tailnet in the Connections window (online/offline, direct or relayed), and
  `--tailscale` prints them. Connecting to a peer by its tailnet name tries its Tailscale IP
  first, with the address you gave as fallback. Hosts can listen on Tailscale only
  (`--tailscale-only`); while Tailscale isn't running nothing listens: `glide-host.exe` logs why
  and tries again every minute instead of exiting, and Glide Host on the Mac shows the reason in
  its menu and starts listening once Tailscale is up. Pairing and key pinning are unchanged, LAN
  mode off also turns this off, and without Tailscale nothing changes. See `docs/TAILSCALE.md`.
- **Managed mode for organizations (preview).** The Mac and Windows host and viewer can enroll with
  Glide Cloud: people sign in through their organization's identity provider, see the hosts they
  may reach, and connect through the cloud relay without opening ports. Encryption stays end to end
  (the relay never sees screen, input, clipboard or files). Org settings (view only, clipboard,
  file transfer, audio, host approval, LAN mode off) are enforced on both ends. A device is only in
  managed mode when it is given a Cloud URL by policy; without one, nothing changes. Glide Cloud
  itself is not generally available yet. See `docs/ENTERPRISE.md` and `docs/DEPLOYMENT.md`.
- **Installers for IT deployment**: a signed `.pkg` for Glide Host and for Glide Viewer on macOS,
  and a per-machine `Glide-X.Y.Z-windows-x64.msi` for Windows (Program Files, Start menu, optional
  firewall rules, start at sign-in for the viewer and the host, policy values as MSI properties).
- **Glide Viewer.app** for macOS ships as its own download, alongside Glide Host.
- **Managed configuration**: Group Policy templates (`Glide.admx`/`.adml`) for Windows and Intune,
  and MDM profiles for macOS (privacy permissions, managed preferences, login items) with a script
  that fills in your signed build's code requirement. See `packaging/mdm/README.md`.
- **Keyboard geometry (ISO and JIS keyboards).** The Windows viewer tells the Mac host whether its
  keyboard layout is ANSI, ISO or JIS (from the active layout: US, common European layouts,
  Japanese). The Mac host uses it for the session's keyboard type and swaps the ISO key next to
  Left Shift with the key left of 1, so those keys type what their caps say.
  `GLIDE_KEYBOARD_TYPE` on the Mac still overrides it.
- **Mac host:** `glide-host --set-listen on|off` saves whether Glide Host listens (host.json
  `"listen"`), and `--login-item` gains `unregister` (removes only the app's own login item);
  `status` also prints the app's login-item state.
- **Mac host log rotation:** `~/Library/Logs/glide-host.log` is rotated at 10 MiB, keeping one
  archive (`glide-host.log.1`).
- **Windows viewer log file:** when the viewer is started from Explorer or at sign-in (no
  console), its messages go to `%LOCALAPPDATA%\Glide\viewer.log`, timestamped and rotated to
  `viewer.log.1` past 2 MiB. Launches from a terminal still print to the terminal.

### Changed

- **New Mac bundle id `dev.brandino.glide.host`** (was `io.github.sudobrandino.glide.host`). macOS
  asks for Screen Recording and Accessibility once more after this update; `install.sh` replaces
  the LaunchAgent left under the old bundle id.
- **Windows viewer installed per machine** (by the MSI, or with a Glide machine policy present): the
  setup window no longer offers to install into `%LOCALAPPDATA%`, and leaves start at sign-in and
  the firewall to the installer. `install.ps1` steps aside when the MSI installed Glide.
- **The MSI takes over start at sign-in.** Installing the MSI over a per-user install removes the
  per-user start-at-sign-in entry and shortcuts, so Glide no longer starts twice, and a per-user
  copy started at sign-in exits when the MSI copy is installed. An MSI installed without "Start at
  sign-in" (the default) keeps a start-at-sign-in entry you set up earlier, now pointed at the
  installed viewer, and Settings still turns it on or off.
- **Busy answer (AuthResult 5) also covers managed sessions.** A paired viewer that connects while
  the host runs a Glide Cloud session is told the host is busy instead of replacing that session.
  Ordinary LAN sessions are still replaced as before.
- **Pairing when two devices ask at once.** If a second device asks to pair while a pairing runs,
  the host stops both and closes the window, naming both devices (name, address, key
  fingerprint), because one of them may be an impostor; open the window again and pair one device
  at a time. Closing the window (*Stop Pairing*, a cancelled `glide-host --pair`, policy) stops a
  pairing in progress, even one both users already confirmed; re-opening a window that is open
  keeps it. After 3 failed pairings the window closes.
- **Windows viewer networking:** the viewer listens on IPv4 and IPv6 (dual-stack), so a Mac that
  dials the PC over IPv6 reaches it, and it tries every address a name resolves to instead of
  only the first, so a stale IPv6 or VPN address no longer makes every dial fail.
- **Config files:** the Mac host and viewer update their config files under a file lock (two
  processes can't overwrite each other's change), write them atomically with mode 0600, and keep
  keys this version doesn't know. The Windows viewer never saves defaults over a config file it
  couldn't read (it opens it read-only and says so), keeps a copy of a damaged file
  (`config.json.bad.*`) before repairing it, and keeps unknown keys.
- **Mac host login item:** `--login-item off` also removes the LaunchAgent `install.sh` set up and
  works on managed Macs. The in-app installer swaps the new copy in with a single rename and
  moves an earlier release's LaunchAgent to the new bundle id.
- **Faster paths, less work per frame.** Mac host: fewer copies on the capture, encode and send
  path. Mac viewer: decoding runs off the network queue with a bounded backlog. Windows host:
  event-driven encoder, paced frames, asynchronous sending, and cursor positions coalesced.
  Windows transport: records are encrypted in place with fewer copies. Windows viewer: less GPU
  and decoder work per frame, fewer idle wake-ups, and per-frame latency timing only while the
  stats HUD or latency test is on (so the Mac menu bar's `glass ~N ms` figure shows only then).
- **MSI build validation (maintainers):** `build-msi.ps1` runs the Windows Installer ICE checks in
  advisory mode by default (errors are printed, the build continues); `-StrictIce` makes ICE
  errors fail the build. The release workflow still runs it advisory: add `-StrictIce` there once
  one release run shows ICE validation works on the runner.
- **Windows viewer: updated cryptography libraries** (x25519-dalek 3, chacha20poly1305 0.11, hkdf 0.13,
  sha2 0.11). The algorithms, key sizes, nonce layout and wire format are unchanged, so viewers and
  hosts of any version still pair and connect with each other; known-answer tests pin this.

### Fixed

- **Mac host:** quitting restores the display arrangement and display modes Glide Host changed
  for a session.
- **Mac viewer:** recovers its video after a decoder failure (it waits for the next keyframe
  instead of showing broken frames), and sends the modifiers you hold when its window gets focus.
- **Windows viewer** recovers from a graphics driver reset (it froze before), retries a video
  decoder that failed to start, sizes its first window for the monitor's DPI, drops a connection
  after 15 s of silence instead of hanging on it, no longer captures the keyboard in a view-only
  managed session, no longer repeats a held hotkey's action, and no longer leaves a key stuck down
  on the Mac after Shift+keypad keys with Num Lock off or AltGr while the keyboard hook was off.
- **Windows host:** an unpaired viewer's input stops within a second, a session that crashes no
  longer leaves the host busy, key releases Windows refused at the end of a session are retried,
  and a stalled hardware encoder is flushed before it is given up on.
- **File transfer:** "Done" is shown only once the files are on disk, and a transfer that stops
  part way leaves each unfinished folder named `<name> (incomplete)` instead of passing for the
  complete one.
- **Audio:** the jitter buffer plays out quiet tails and drains excess delay faster; the Windows
  audio output no longer races mute and format changes.
- **Mac host:** stopping it with SIGTERM (launchd, `install.sh`, the pkg, Homebrew), the
  installer's quit, a relaunch or moving itself to Applications now ends managed sessions, sends
  queued audit events and restores displays, like menu Quit; tailscale-only mode no longer briefly shows "Tailscale is not running" when LAN mode
  is turned back on.
- **Pairing:** cancelling a pairing that came in over Tailscale no longer causes a second prompt
  on the fallback address or uses up a rate-limit attempt; a viewer retrying a pairing after a
  network drop takes over its own stale attempt instead of triggering the "two devices tried to
  pair" warning; on the Mac, a pairing stopped by organization policy no longer counts against the
  viewer's rate limit.
- **Windows host:** `--tailscale-only` follows a changed Tailscale address and stops listening
  when Tailscale stops; a persistent accept error no longer floods the log.
- **`install.ps1`:** if Windows put the Tailscale adapter on a Public network, it explains why
  Glide is unreachable there and offers a firewall rule limited to that adapter and tailnet
  addresses.

### Security

- **Release signing and supply chain:** tag releases must be signed with an Apple Developer ID
  (notarized) and with Azure Artifact Signing on Windows, and fail if those credentials are
  missing, unless a maintainer sets the explicit `GLIDE_ALLOW_UNSIGNED` override (the Mac apps then
  keep the self-signed "Glide Release Signing" certificate, the Windows files are unsigned, and
  the release notes open with a notice saying so). Signing runs only in the protected `release`
  environment. A daily and per-change `cargo audit` workflow checks the Windows dependencies, the
  Python vector tools install from hash-pinned requirements, and the Homebrew tap refuses to move
  to an older version except for a deliberate rollback. Maintainers: see `docs/RELEASING.md`.
- **Windows host refuses to run as administrator (behaviour change).** `glide-host.exe` started
  with "Run as administrator" (UAC on) now shows a message and exits, because paired Macs could
  then control administrator windows. **A scheduled task set to "Run with highest privileges", or
  any other elevated launch, stops starting the host after this update:** change the task to run
  without highest privileges, or add `--allow-elevated` to accept the risk. With UAC off nothing
  changes.
- **Clipboard privacy (behaviour change).** Password-manager (concealed) items synced with
  `syncConcealed` on now arrive marked concealed (kept out of clipboard history and cloud
  clipboard on Windows, `org.nspasteboard.ConcealedType` on the Mac), and emptying the clipboard
  on one side clears the other only if it still holds what Glide put there. **Concealed items no
  longer sync with a 0.4.0 peer, even with `syncConcealed` on,** because it can't keep them out of
  clipboard history; update both sides.
- **Pre-authentication limits:** connections that haven't finished the handshake are capped in
  total and per IPv4 address or IPv6 /64 (the Windows host also gives the first handshake message
  2 s); a rate-limited peer can't push anyone out, and a pairing in progress, dialed and relay
  sessions are never evicted. Pre-authentication log lines are budgeted per address.
- **Rate limiting per address:** failed attempts back off per address (1 s doubling to 60 s), so
  one device on a home network no longer locks out the others on the same IPv6 /64. A whole /64
  is blocked once 8 of its addresses fail within 10 minutes, except link-local and Tailscale IPv6
  addresses and ones that completed a session in the last 24 hours; the Windows viewer tracks a
  pinned Mac on its exact address only.
- **Managed devices fail closed:** a device given a Cloud URL keeps LAN mode off while it doesn't
  know its org's settings (before enrolling, while its enrollment can't be read, after it was
  damaged or revoked without settings) and when the Cloud URL is invalid. Only the cloud's
  `device_revoked` answer revokes a device; other refusals keep its credentials and retry, and
  after 3 in a row it shows "credentials refused" instead of "offline".
- **Received file names made inert on Windows:** file types Explorer acts on just by listing or
  previewing them (`.url`, `.lnk`, `.pif`, `.scf`, `.library-ms`, `.search-ms`, `.theme`,
  `.deskthemepack`, `.msstyles`, `desktop.ini`, `.{CLSID}` and others) are saved with `.txt`
  appended, so a remote icon path can't leak your Windows credentials.
- **Key material:** the Windows viewer and host wipe Noise session keys, DH results and identity
  keys from memory when done with them, and publish new key files without ever replacing one a
  concurrent start wrote (also on FAT/exFAT and network shares).

## [0.4.0] - 2026-11-18

Saved connections on the Windows viewer, and a first preview of the reverse direction: controlling
a Windows PC from a Mac. Protocol version 2 (unchanged). Screen Recording and Accessibility grants
from 0.3.x carry over.

### Added

- **Mac host: a Settings window.** Menu bar → **Settings…** (⌘,), or the setup window's
  **Settings…** button, gathers everything Glide Host keeps in one place: start at login, the PC's
  address, listening, display mode and virtual display, paired viewers (with key, pairing date,
  Unpair and Pair New Viewer), clipboard, audio and file transfer (with the received-files folder),
  and **Reset Settings**, which keeps your paired viewers. Display changes apply at once, sharing
  changes from the next connection.
- **Mac host: connecting out to the PC is now optional at startup.** Turn off **Connect out to the
  PC automatically when Glide Host starts** (Settings → Connection, host.json
  `"connectAtLaunch": false`) to keep the PC's address without dialing it at login; the menu bar's
  new **Connect to PC** item (or **Connect Now** in Settings) dials it when you want, and **Stop
  Connecting to PC** stops it. The default is unchanged: a saved address is dialed at startup.
- **Mac host: clipboard sync and audio can be switched off** on the Mac (Settings → Sharing,
  host.json `"clipboard": {"enabled": false}` and `"audio": {"enabled": false}`).

- **Control a Windows PC from a Mac (preview).** Glide now works in the other direction too: run
  `glide-host.exe` on the PC and `glide-viewer` on the Mac. It pairs the same way (a 6-digit code
  confirmed on both screens) and streams hardware H.264/HEVC with keyboard, mouse and the PC's
  cursor. Command, Control and Option on the Mac map to Control, Windows and Alt on the PC. The PC
  listens on port 7421, so it can run next to the existing viewer. Audio, clipboard, file transfer
  and the sharp 4:4:4 layer are not in this direction yet. See `docs/WINDOWS_HOST.md`.
- **Windows viewer, saved connections:** the viewer remembers the Macs you connect to. *Connections…*
  in the Glide menu and the tray lists them (grouped, with pairing state and last use) and switches
  between them; the tray's **Connect to** submenu switches in one click. `--connection NAME` starts
  with a saved connection (and makes it the default), `--list-connections` prints them. The Mac
  address you already set up becomes the first saved connection.
- **Windows viewer, Settings window:** *Settings…* in the Glide menu and the tray now opens a real
  settings window instead of the config file: start at sign-in, connecting right away at sign-in,
  stream mode, keyboard and scrolling, audio, clipboard, file transfer (folder and limits), the
  listen port, allowed Mac addresses, paired Macs (unpair) and this viewer's key fingerprint. Typed
  values are checked before they are saved; most changes apply at once, and Glide offers to restart
  for the few that need it. The config file is still one click away (Advanced).
- **Mac viewer, Connections and Settings windows (preview).** `glide-viewer` now has a full
  connection manager: the saved PCs with address, pairing state and last use, grouped, with
  favorites first and a search field. Connect with Return or a double-click; add, edit (name,
  address, port, group, favorite), duplicate, remove and unpair from buttons or the right-click
  menu. Remove and Unpair ask first, and removing a connection also forgets its pairing unless
  another connection uses the same address, as in the Windows viewer. **Settings…** (⌘,) holds the
  modifier mapping (applied to a running session at once), a new **Open sessions in full screen**
  option, and this Mac's viewer key fingerprint with a Copy button. The app has standard Glide
  Viewer, Edit and Window menus. Disconnect (⌃⌥⇧Q, or closing the session window) returns to the
  Connections window instead of quitting; launching with no arguments opens that window and never
  connects on its own.
- **Mac viewer, session shortcuts:** a way out of a streaming session from the keyboard. ⌃⌥⇧Q
  disconnects, ⌃⌥⇧F toggles full screen, ⌃⌥⇧K releases the keyboard so ⌘Tab and other Mac
  shortcuts work on the Mac until you click back into the session, ⌃⌥⇧D reconnects, and
  ⌃⌥⇧Space opens a session menu at the pointer. They are never sent to the PC (the Control, Option
  and Shift presses included), work with and without the Accessibility permission and in full
  screen, and follow the physical Mac keys whatever the modifier mapping. The menus and Settings
  show them, and a short hint appears when a session starts and when it enters full screen.
  The menus use them as the key equivalents for Disconnect, Reconnect and full screen.

### Changed

- **Windows viewer, start at sign-in:** when Windows starts the viewer at sign-in, it now opens
  without connecting: the window and tray icon are there, but it doesn't dial the Mac or wait for
  it until you press Enter or click in the window, or choose **Connect** in the Glide menu or the
  tray. Starting it yourself still connects right away. Existing sign-in entries switch over by
  themselves the next time the viewer starts. To connect at sign-in as before, turn on
  **Connect to the Mac right away when Glide starts at sign-in** in Settings → General.
- **Downloads:** the Windows zip now also holds `glide-host.exe`, and Glide Host for the Mac now
  also holds `glide-viewer` (Homebrew links it as `glide-viewer`). `install.ps1` installs and
  updates both Windows programs together.

### Fixed

- **Mac host:** a PC address given as a bare IPv6 address (`fe80::1`, no brackets) was dialed as
  host `fe80`, port 1. It is now dialed on port 7420; use `[fe80::1]:PORT` for another port.

## [0.3.1] - 2026-11-15

Fixes from a fresh-install test on a MacBook. Protocol version 2 (unchanged). Screen Recording and
Accessibility grants from 0.3.0 carry over.

### Added

- **Mac setup:** when **Allow…** opens the Screen Recording or Accessibility list in System
  Settings, a small panel beside it shows Glide Host's icon. If Glide Host isn't in the list, drag
  the icon in instead of hunting for the app with the **+** button. The panel closes once the
  permission is granted or System Settings closes.

### Changed

- **Mac, laptop with the lid open and no external monitor:** Glide no longer changes the built-in
  display's resolution while the PC is connected. It streams the built-in display as it is, scaled
  to fit the PC's window, instead of mirroring a PC-sized virtual display onto it. With an external
  monitor, or with the lid closed, nothing changes. Set `whenMonitorAttached` to `"mirror"` to keep
  the old behavior.

## [0.3.0] - 2026-11-14

Setup without Terminal, connections in either direction, and the fixes from a full-codebase
review. Protocol version 2 (unchanged; the pairing and backoff rules in `docs/PROTOCOL.md` §2.3–2.5
changed). Updating from 0.2.0 asks for Screen Recording and Accessibility once more, because
releases are now signed with the project's own certificate; after that the grants carry over.

### Added

- **Setup without Terminal.** The Mac host ships as a `.dmg`: drag Glide Host to Applications and
  open it. A setup window walks through starting at login, Screen Recording and Accessibility
  (with live status and the right Settings page), the connection (this Mac's address, and the
  PC's) and pairing. It opens by itself while something is missing, from the menu bar (Set Up
  Glide Host…), and when the app is opened again. Opening a newer download while Glide Host runs
  offers to replace it. On Windows, running `glide-client.exe` opens a setup window that installs
  the viewer (Start menu entry), asks for the Mac's address with a Test button, adds the firewall
  rule with one administrator prompt and can start Glide at sign-in. Both reopen from the Glide
  menu / tray (Set up…).
- **Either side can connect.** The host always listens and also dials the PC once it knows its
  address; the viewer dials the Mac and also listens. So when the network only allows one
  direction (say, a Mac on its own segment that may reach the PC), Glide still connects, without
  choosing a "mode". `"listen": false` (host.json) / `"accept_incoming": false` (viewer) or
  `--no-listen` on either side turn listening off.
- The Mac host starts at login as a login item (System Settings → General → Login Items) instead
  of a script-written LaunchAgent; `glide-host --login-item on|off|status` does the same from a
  script. The host now has an app icon.

- **Guided installers.** On the Mac,
  `curl -fsSL https://raw.githubusercontent.com/sudoBrandino/glide/main/install.sh | bash`
  downloads the latest release, checks it against `SHA256SUMS`, installs the app and its
  LaunchAgent, replaces an older Glide Host that would compete for the screen, walks through
  Screen Recording and Accessibility (clearing grants left over from a previous version), asks
  which side connects and opens the pairing window. On Windows,
  `irm https://raw.githubusercontent.com/sudoBrandino/glide/main/install.ps1 | iex` does the same
  for the viewer: it installs it where an existing viewer lives, so firewall rules keep applying,
  offers a firewall rule and Start menu and sign-in shortcuts. Run either again to update or to
  change the connection. Both have `--uninstall` / `-Uninstall`.
- **Homebrew:** `brew install --cask sudobrandino/glide/glide-host`, then `glide-setup` (the same
  installer, shipped inside the app); run `glide-setup` again after `brew upgrade`.
- `glide-host --permission-status` reports whether Screen Recording and Accessibility are granted,
  without prompting. The installer uses it to notice the grants as soon as you make them.

### Fixed

- A Glide Host opened from Finder or the Dock was taken for the login item (macOS sets the same
  variable for both), so a new download opened next to a running host quit after a minute instead
  of offering to replace it, and Restart / Quit Until Next Login assumed launchd would restart it.
- After an update, macOS refused to start the login item (it is tied to the exact build). Opening
  the new Glide Host now registers it again, and the login item takes over.

- Updating by dragging a new Glide Host over the running one and opening it now restarts into
  the new version. Before, the host stopped and nothing started again. The old LaunchAgents are
  removed only once the new copy is in place, and a failed copy puts the old app back.
- A `host.json` that can't be read is never overwritten any more (saving the PC's address,
  finishing setup, `--set-connect`): it used to be replaced with defaults, which dropped the
  paired viewers. The setup window shows what is wrong with the file instead.
- The Mac no longer keeps capturing the screen when a viewer disconnects while capture is still
  starting, and ending a session is now done on that session's own queue (a viewer replacing a
  half-open session could crash the host or start a second dialer).
- On networks where only the Mac can reach the PC, pairing no longer stalls for up to a minute:
  the viewer doesn't count "pairing closed" answers or leftover connections against the Mac, the
  host doesn't charge its own failed dials to the PC's address, and the host doesn't dial an
  unpaired PC until its pairing window opens.
- When the Mac's address changes (a new DHCP lease), a PC that only accepts the Mac's connections
  lets it back in after it proves the paired key, instead of refusing it until it is re-paired.
  Refused connections show in the viewer's status line.
- A viewer reporting a tiny window size can't make the Mac capture 0×0 any more.
- `install.sh` copies the new app next to the old one and swaps it in, so a failed copy leaves the
  old host installed. It reuses a copy the setup window put in /Applications instead of adding a
  second one.

### Security

- Pairing prompts on both sides: Cancel is now the default button (Return/Escape), confirming is
  possible only after 1 s, and the prompt no longer takes keyboard focus from the app you are
  typing in. The viewer shows the address the connection actually came from.
- An unpaired viewer accepts a pairing started by a Mac that connects to it only for 15 minutes
  after it starts or its setup dialog is used (or from the tray's *Allow the Mac to pair*), and
  doesn't ask for pairing at all when the Mac's pairing window is closed.
- Release builds of the viewer ignore the test variables (`GLIDE_PAIR_CONFIRM` and friends), so a
  variable left set can't confirm a pairing; they need the `test-hooks` build feature.
- `install.ps1` runs its elevated firewall step through PowerShell's full path with an encoded
  command, and quotes paths with typographic apostrophes correctly. `install.sh` stops when a
  GitHub build-provenance check fails (when the GitHub CLI can run it).
- Unauthenticated connections can no longer grow the host's log without bound; security events
  (unknown viewers, pair requests) have their own budget so connection noise can't hide them.
  Glide v1 viewers now go through the same rate limit as everyone else.
- The release workflow loads the signing identity only for tag pushes, not for pull requests.

### Changed

- Releases are signed with the project's self-signed certificate ("Glide Release Signing")
  instead of ad hoc, so the Screen Recording and Accessibility grants survive updates. The first
  update to such a build asks for them once more. `tools/make-host-app.sh` can sign from a separate
  keychain (`GLIDE_SIGN_KEYCHAIN`).

- The LaunchAgent keeps the host running only while the app exists (`KeepAlive` `PathState`):
  deleting the app no longer leaves launchd retrying in the background. Run the installer once
  to switch an existing install over.
- `tools/install-host.sh` is now a thin wrapper around `install.sh`.

## [0.2.0] - 2026-11-14

The first public release. Protocol version 2.

### Added

- **Mac host** (`Glide Host.app`, Swift): ScreenCaptureKit capture, VideoToolbox hardware
  encoding (HEVC 4:2:0 low latency, HEVC 4:4:4, H.264 fallback) and CGEvent input injection,
  with the cursor shape sent to the viewer.
- **Windows viewer** (`glide-client.exe`, Rust): Media Foundation hardware decoding through
  D3D11, a flip-model swap chain, raw keyboard and mouse capture, and the Mac cursor shown as the
  native Windows cursor.
- **Hybrid mode:** HEVC 4:2:0 while the screen changes, then a 4:4:4 refinement layer once it
  settles, so text is pixel-exact at rest. `fast` (4:2:0 only) and `sharp` (4:4:4 on every
  frame) are also available. The viewer only offers hybrid and sharp when its GPU decodes the
  embedded HEVC 4:4:4 test clip.
- **View size matching:** the host captures at the viewer monitor's physical size and
  re-captures when the window moves to another monitor, so video is drawn 1:1. An automatic
  display-mode policy (`crisp`, `retina`, `smooth`, `manual`) picks a matching Mac display mode
  and restores the previous one after the viewer disconnects.
- **Either side can connect:** the viewer dials the host (port 7420), or the host dials a viewer
  running `--listen` (`glide-host --connect`, or `connect` in `host.json`), with automatic
  redial and reconnect.
- **Clipboard sync** of text and images in both directions. Clipboard items that password
  managers mark private are not sent unless you opt in.
- **Audio:** Mac system audio is played on the PC through a drift-correcting jitter buffer.
- **File transfer** in both directions: drag and drop, menu pickers, and Finder copy with
  Ctrl+Alt+Shift+V. Received names are sanitized, nothing is overwritten, every file is verified
  with SHA-256, and received files are marked as downloaded (macOS quarantine, Windows
  Mark-of-the-Web).
- **Host menu bar:** connection state, viewer, stream statistics and latency, Disconnect, Pause,
  Pair New Viewer…, Paired Viewers, Display Mode, Send Files to Viewer…, Recent Transfers, Open
  Log, Restart and Quit. The host runs as a per-user LaunchAgent (`tools/install-host.sh`), keeps
  the system awake while hosting and the display awake during a session.
- **Viewer UX:** `config.json` settings, a tray icon, a stats overlay (HUD), a connection bar and
  Glide menu, hotkeys, toasts, borderless fullscreen (F11, Alt+Enter), and window placement
  remembered per monitor. The window stays open across disconnects and reconnects on its own.
- **Latency instrumentation:** a per-stage latency breakdown in the HUD, the host log and the
  menu bar, a glass-to-glass test pattern (`--latency-test`), and `glide-host --encode-bench`.
- **Release packaging:** a `VERSION` file as the single source of the version,
  `glide-host --version` and `glide-client --version`, the version in the host menu and the
  viewer tray menu, and release zips with `SHA256SUMS` built by `tools/release.sh` or the release
  workflow. See [`docs/INSTALL.md`](docs/INSTALL.md).
- Multi-monitor: choose which Mac display to stream from the viewer's Glide menu (**Show Mac
  display**) or cycle with **Ctrl+Alt+Shift+→ / ←**; the Mac menu bar has a matching
  **Streamed Display** submenu. The choice is remembered per host and re-selected on reconnect,
  even if the display's ID changed. Unplugging the streamed display falls back to the main one
  and switches back when it returns. New protocol messages (§3.5, capability bit 13) are ignored
  by older hosts and viewers.
- Input extensions (protocol §3.6, capability bit 12; older hosts and viewers keep the previous
  behavior):
  - Touchpad and high-resolution wheel scrolling arrives on the Mac as smooth pixel scrolling with
    gesture phases; a notched wheel scrolls like a Mac mouse wheel (3 lines per notch).
  - **Relative mouse** for games and 3D apps: **Ctrl+Alt+Shift+G** or Glide menu → Input. The pointer
    is hidden and held in the window and raw mouse motion is sent to the Mac.
  - Caps Lock and Num Lock stay in sync with the PC (its LEDs stay right); with Num Lock off the
    keypad is Home/End/arrows on the Mac too.
  - Media keys: play/pause, next, previous and stop control the Mac; volume keys stay on the PC,
    where the Mac's sound plays.
- Glide menu → **Input**: switch Ctrl as Command (Win as Control) on or off at runtime, and
  **Natural scrolling** (reverses the direction; config `natural_scrolling`).
- Host: `GLIDE_KEYBOARD_TYPE=ansi|iso|jis`, `GLIDE_SCROLL_LINES`, `GLIDE_SCROLL_PIXELS` for tuning.
- `docs/THREAT_MODEL.md`: what pairing protects and what it doesn't, trust in the LAN, and the
  host-dials (listen) mode.
- Both sides' message decoders are fuzzed on every CI run (`cargo test`, `glide-selftest`), and
  CI now runs `cargo clippy` with warnings as errors and a gitleaks secret scan.

- **Virtual display, on by default:** when a viewer connects, the Mac host creates a virtual monitor
  with the viewer's exact pixels and monitor refresh rate and streams it 1:1. The Mac no longer
  renders a 4608 px-wide desktop for ScreenCaptureKit to downscale, a 120/144 Hz viewer gets a
  120/144 Hz panel (less compositor wait), and your monitor's mode is no longer switched to fit the
  viewer. A 4K viewer gets a panel that looks like 1920×1080 at HiDPI, and a 1440p viewer gets
  2560×1440 at 1x. The Display Mode setting still chooses HiDPI or 1x.
  - **With a monitor attached,** the monitor mirrors the virtual display while the viewer is
    connected. There is one desktop at the viewer's size, the viewer sees every window, and nothing
    moves to a hidden screen. Ten seconds after the viewer leaves, the mirror ends, your monitor's
    own mode comes back, and the virtual display is removed.
  - **On a headless Mac** it is the only screen and is kept.
  - **If your monitor already matches the viewer exactly,** Glide streams the monitor.
  - **Options:** `"whenMonitorAttached": "extend"` (beside your monitor, made main) or `"stream"`
    (the old behavior), `"lifetime": "always"`, and `"refreshRate"`.
  - **Opting out:** set `"virtualDisplay": {"enabled": false}` or untick it in the menu. A
    `--display` pin also turns the default off.
  - It uses a private macOS API. Glide falls back to the physical display, with a log line and a
    menu status, if the API is missing or fails.
  - `glide-host --virtual-display-selftest` checks it on your Mac.
  - The display picker lists it as "Glide Virtual Display", and **Automatic** means it.
  - See `docs/VIRTUAL_DISPLAY.md`. No protocol change: ClientHello's `max_fps` carries the
    viewer's refresh rate.

### Security

- **Noise XX handshake** (`Noise_XX_25519_ChaChaPoly_SHA256`) between long-term keys: the Mac's in
  `host-key`, the PC's protected with DPAPI. There are no passwords and no accounts.
- **Key pinning in both directions.** A viewer is paired once with a 6-digit code that both
  screens show and the user confirms on both. The viewer refuses a Mac whose key changed
  ("HOST KEY CHANGED") before revealing its own key.
- ChaCha20-Poly1305 record layer with per-direction counters. Any decryption failure closes the
  connection.
- Pre-authentication limits on both sides: wall-clock deadlines, size-capped records, per-address
  backoff (1 s to 60 s), at most 4 pending connections on the host (2 per source address), and on
  the viewer in listen mode an IP allowlist or trust-on-first-use pinning of the host's address.
- Only an authenticated viewer can replace the active session.
- Mac host: mouse and wheel messages with invalid numbers (NaN, infinity, absurd wheel
  deltas) are dropped. Before, a paired viewer could crash the host with one.
- Viewer: a misbehaving or compromised Mac can no longer exhaust the PC's memory or CPU through
  rapid file offers with huge path lists, endless new cursor shapes or display names, or a tiny
  clipboard PNG with a giant embedded colour profile. Oversized cursor shapes are ignored.
- Both sides: checking a file offer for a name that is both a file and a folder is now
  O(n log n) instead of building every folder prefix (~1 GB for a hostile 10 000-file offer).

### Changed

- Volume and mute keys pressed in the viewer now change the PC's volume instead of being sent to
  the Mac (where they had no effect).
- Received file names: if shortening a very long name would leave a Windows device name such as
  `CON`, it gets a `_` prefix like any other device name (protocol §6.3, new step 5).

These matter only if you ran a development build from before this release (protocol v1):

- Protocol v2 is not compatible with v1. Each side recognizes the other's version and says that
  the other side needs an update.
- The v1 password is gone. `host.json` `salt`/`password`, `password.dpapi`, `--password` and
  `GLIDE_PASSWORD` are ignored (and left in place), and each viewer must be paired once.

### Fixed

- The host follows the display that is actually live instead of the main display it saw at
  launch, so input keeps covering the whole screen after the lid closes or a monitor is swapped.
- The host no longer treats a removed display as online: CoreGraphics returns -1, not 0, for a
  vanished display ID.
- Mouse: clicks landed up to 1 point up and to the left of the pointer, increasingly toward the
  right and bottom edges, and the last row and column of the Mac's screen were unreachable (Dock
  autohide at the bottom, hot corners on the right).
- Horizontal scrolling (tilt wheel, touchpad) went the wrong way on the Mac.
- Mouse movement now carries motion deltas, so 3D views, games and some sliders respond to drags.
- After opening the Glide menu with Ctrl+Alt+Shift+Space, typing a plain letter could fire a viewer
  hotkey (H toggled the stats, D reconnected) and the next Space could stay held down on the Mac.
- Keys held when pressing Ctrl+Alt+Del (or when a UAC prompt appears) no longer stay held on the Mac.
- Mac volume and media keys sent by the viewer now act on the system (they were ordinary key
  events the system ignored); media play/pause/next/previous no longer vanish when the viewer has focus.
- ISO keyboards: the key left of 1 and the extra key left of Z were swapped on Macs with an ISO
  keyboard type, as macOS's own driver swaps them.
- Keyboard and mouse input reach the network through a queue, so neither a file upload nor a
  network that silently drops makes the PC's keyboard freeze. Reconnect, Disconnect and Forget
  host no longer hang the viewer on a stalled connection, a send that makes no progress for 5 s
  ends the connection, and if Windows dropped the keyboard hook after a stall the viewer puts it
  back.
- After a stall, queued mouse motion is merged instead of replaying seconds of stale movement on
  the Mac, and a high-rate mouse in relative mode no longer builds a backlog.
- Relative mouse: the pointer is held in the window again after Ctrl+Alt+Del or a UAC prompt
  (before, it could wander out).
- Viewer: a bitmap on the Windows clipboard with unusual colour masks could crash debug builds
  and got wrong colours in release builds. `--probe`'s video parameter parser no longer panics
  on a truncated NAL unit.

### Known limitations

- Host: macOS 14 or later on Apple silicon only. Viewer: Windows 10/11 x64 only. One viewer at a
  time.
- LAN only, over TCP. There is no relay or NAT traversal.
- The Mac app is signed ad hoc and not notarized; see [`docs/INSTALL.md`](docs/INSTALL.md) for the
  Gatekeeper workaround. With an ad-hoc signature, macOS may ask for the privacy permissions again
  after each update.
- The viewer exe is not code-signed, so Windows SmartScreen warns on first run.
- The virtual display (on by default) uses `CGVirtualDisplay`, an undocumented macOS API that an
  update may change; Glide falls back to the physical display if it's unavailable. While a viewer
  is connected, an attached monitor mirrors the virtual display, so its resolution changes for the
  session and is restored afterwards. Turn it off in the menu bar or with
  `"virtualDisplay": {"enabled": false}` ([`docs/VIRTUAL_DISPLAY.md`](docs/VIRTUAL_DISPLAY.md)).
- A paired Mac that floods the viewer with video-configuration messages can make the viewer
  unresponsive until it disconnects (see [`docs/THREAT_MODEL.md`](docs/THREAT_MODEL.md)).

[Unreleased]: https://github.com/sudoBrandino/glide/compare/v1.1.0...HEAD
[1.1.0]: https://github.com/sudoBrandino/glide/compare/v1.0.0...v1.1.0
[1.0.0]: https://github.com/sudoBrandino/glide/compare/v0.9.7...v1.0.0
[0.9.7]: https://github.com/sudoBrandino/glide/compare/v0.9.5...v0.9.7
[0.9.5]: https://github.com/sudoBrandino/glide/compare/v0.9.4...v0.9.5
[0.9.4]: https://github.com/sudoBrandino/glide/compare/v0.9.3...v0.9.4
[0.9.3]: https://github.com/sudoBrandino/glide/compare/v0.9.2...v0.9.3
[0.9.2]: https://github.com/sudoBrandino/glide/compare/v0.9.1...v0.9.2
[0.9.1]: https://github.com/sudoBrandino/glide/compare/v0.9.0...v0.9.1
[0.9.0]: https://github.com/sudoBrandino/glide/compare/v0.8.8...v0.9.0
[0.8.8]: https://github.com/sudoBrandino/glide/compare/v0.8.7...v0.8.8
[0.8.7]: https://github.com/sudoBrandino/glide/compare/v0.8.6...v0.8.7
[0.8.6]: https://github.com/sudoBrandino/glide/compare/v0.8.5...v0.8.6
[0.8.5]: https://github.com/sudoBrandino/glide/compare/v0.8.4...v0.8.5
[0.8.4]: https://github.com/sudoBrandino/glide/compare/v0.8.3...v0.8.4
[0.8.3]: https://github.com/sudoBrandino/glide/compare/v0.8.2...v0.8.3
[0.8.2]: https://github.com/sudoBrandino/glide/compare/v0.8.1...v0.8.2
[0.8.1]: https://github.com/sudoBrandino/glide/compare/v0.8.0...v0.8.1
[0.8.0]: https://github.com/sudoBrandino/glide/compare/v0.7.2...v0.8.0
[0.7.2]: https://github.com/sudoBrandino/glide/compare/v0.7.1...v0.7.2
[0.7.1]: https://github.com/sudoBrandino/glide/compare/v0.7.0...v0.7.1
[0.7.0]: https://github.com/sudoBrandino/glide/compare/v0.6.1...v0.7.0
[0.6.1]: https://github.com/sudoBrandino/glide/compare/v0.6.0...v0.6.1
[0.6.0]: https://github.com/sudoBrandino/glide/compare/v0.5.1...v0.6.0
[0.5.1]: https://github.com/sudoBrandino/glide/compare/v0.5.0...v0.5.1
[0.5.0]: https://github.com/sudoBrandino/glide/compare/v0.4.0...v0.5.0
[0.4.0]: https://github.com/sudoBrandino/glide/compare/v0.3.1...v0.4.0
[0.3.1]: https://github.com/sudoBrandino/glide/compare/v0.3.0...v0.3.1
[0.3.0]: https://github.com/sudoBrandino/glide/compare/v0.2.0...v0.3.0
[0.2.0]: https://github.com/sudoBrandino/glide/releases/tag/v0.2.0
