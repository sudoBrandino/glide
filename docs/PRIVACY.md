# Privacy policy

Glide is a remote desktop. Its job is to send your screen, sound, keyboard, mouse, clipboard and
files from one of your computers to another. This page says what it sends, where, and how to stop
it. It describes what the code in this repository does; if the two ever disagree, the code is
wrong and that is a bug: please report it ([SECURITY.md](../SECURITY.md)).

**In short:** this program will not transfer any information to other networked systems unless
specifically requested by the user or the person installing or operating it. In normal use Glide
talks only to the computers you pair it with. There are two exceptions, both off until somebody sets them up:
a [meeting point](#meeting-point-only-if-you-set-one), a server you choose to reach your computers from anywhere, and
[managed mode](#managed-mode-glide-cloud), which only an organization's administrator can turn on.

Glide has no telemetry, analytics, crash reporting or advertising. There is no
Glide account. It looks for new versions of itself [only if you say so](#installing-and-updating).

A computer announces itself in the local network (Bonjour/mDNS, `_glide._tcp`) only while its pairing window
is open (**Pair a computer**, on a Mac **Pair New Viewer…**, two minutes at most), so that the device you pair can find it. That stops when
the window closes or a device is paired. The announcement carries the computer's name and port and nothing
else: no version, no key, and no user name beyond what is in the computer's name. Like every announcement of
this kind it also names the computer's local addresses. Outside pairing Glide announces nothing.
With `--tailscale-only`, Glide never announces itself.

Glide looks for such announcements only while you add a computer (**Add computer**, or `glide connect` without an
address on Linux). For that the system's own service asks the local network who offers `_glide._tcp`; Glide opens no
port. Computers there can see that your computer asks. The question carries no name, version or key.

## What Glide sends, and to whom

### Between your own computers (always)

| What | Sent to | When | How to stop it |
|---|---|---|---|
| Screen video, the sound the computer plays, cursor, clipboard (if on), files you transfer, the names, sizes and dates in the folders that the viewer opens | the viewer you paired | while a session runs | end the session, or quit Glide |
| What your microphone hears | the Linux computer you control | only after you choose **Use your microphone on the other computer** in that session, and only while a program there records | click the microphone in the bar, or disconnect. It also goes off when your computer is locked or sleeps |
| The addresses of the computer's network cards, so that the other one can wake it later | the viewer you paired | when a session starts | turn off the power commands (Mac: Settings → Sharing; Windows: This computer) |
| Wake packets with the address of the network card | your own network, for every device in it to see | when you press **Wake**, or connect to a computer that doesn't answer | don't connect |
| Keyboard and mouse input, clipboard (if on), files you transfer, the viewer's screen size | the host you connect to | while a session runs | disconnect |
| With text from the clipboard: its look (fonts, colors, tables, links), and the picture of it that a program such as Excel offers. Glide first takes out the address of the page it was copied from, pictures in it, links to files, scripts, and the author and title of a document. For text that a password manager marks, no look is sent | the other computer | when you copy formatted text while the clipboard is synced, both ways | turn off clipboard sync |
| The text on your clipboard, typed there like on a keyboard. Also if a password manager marks it, or clipboard sync is off | the host you connect to | only when you choose **Type the clipboard**, once for each time | don't choose it. Any key or click stops it |
| The handshake: public keys and the viewer's name. The 6-digit code you compare is worked out on each computer, not sent | the other computer | when you connect or pair | don't connect |
| A lookup of the computer's address in DNS, to learn its name | your network's DNS (usually your router); for a `.local` name the computers in your local network | after connecting to a computer with a private address such as 192.168.1.20 | save the computer by its name or its Tailscale address |
| The start of a handshake (one-time keys, not the viewer's name) | the addresses of that computer's network cards that lie in the network you are in, at most four. Also with a VPN on, and then around it | when you connect to a paired computer, to take the direct way; on an iPhone or iPad also once the network changes in a session | turn off the power commands on that computer, and connect once |
| A lookup of that name, and the start of a handshake (one-time keys, not the viewer's name) | the same, and the computer that answers to the name | when a paired computer doesn't answer at its saved private address, or another one does | as above, or remove the computer |
| The computer's name, port and local addresses, as an announcement (Bonjour/mDNS) | everyone in the local network | while the pairing window is open | close the pairing window |
| The question which computers wait to be paired (Bonjour/mDNS), and a lookup of the names found | everyone in the local network | while **Add computer** is open, or with `glide connect` without an address | on Linux give the address; on a Mac turn off **Local Network** for Glide in System Settings (that also stops its connections in your network) |
| A plain TCP connection attempt, no data | the address you typed | when you press **Test** | don't press Test |
| The same at the three ports Glide uses (7420, 7421, 7422), to learn which one answers | the address you gave without a port | when you connect to a computer you haven't paired with yet, or press **Test** | give the port, such as `192.168.1.20:7421` |

Every session is encrypted end to end (Noise XX with ChaCha20-Poly1305) between the two computers.
The computers involved are always ones you name: an address you type, a saved connection (also by the
name it has on your network, if its address changed), or a peer you pick from your Tailscale tailnet. A computer that may be controlled listens for connections on one TCP port (7420 on a Mac, 7421 on
Windows, 7422 on Linux), and sends the picture from the same UDP port where it can. A Windows PC you control others from listens on 7420 only when you let the
other computer connect to it. A
direct session needs a key pinned by pairing, or a new pairing during a window you open and a code
confirmed on both screens. (Managed mode adds sessions that the organization's Glide Cloud
authorizes instead; see below.) See [THREAT_MODEL.md](THREAT_MODEL.md).

### The iPhone and iPad app

The app only controls other computers. It follows the same rules as the other viewers: it talks to the
computers you add, and to nobody else but a [meeting point](#meeting-point-only-if-you-set-one), if you or one of those computers has one. Its key is in the iPhone's or iPad's Keychain and never leaves the
device. The saved computers (name, address, key fingerprint) stay in the app; like any app's data they are
part of the device's own backup. Clipboard sync starts off. **Paste** sends text or a picture to the
other computer. **Copy from** requests text or a picture from it. Glide enables sync briefly for these
actions. **Type the clipboard** sends text as typing, even with sync off. iOS asks once whether Glide may
find devices in the local network. It needs that to reach a computer there. While you add a computer,
and on the first page as long as there is none, the app also asks that network (Bonjour) for computers that are waiting to be paired. It connects to none of
them until you choose one.

The list shows each computer's screen as it was at the end of your last session. For that the app keeps one picture of each computer,
at most 1200 pixels wide. It stays on the device, can't be read while the device is locked, isn't in a backup, and is
covered in the app switcher. There is never one of a lock or sign-in screen, and none of a computer that doesn't say whether it shows
one. Other windows can be in it, also one that asks for a password, and whoever holds your unlocked device can see it. **Keep the last
picture** in the app's settings turns this off and deletes all of them at once. A picture also goes when you unpair or remove its computer.

Files and photos go to the other computer only when you pick them; the app sees nothing else in Files or Photos. It copies them into a
folder of its own while they are sent and deletes the copy afterwards. Files that you download, or that a paired computer sends during a session, are kept
in the app on your device, not in a backup, until you delete them under **Received files**. Other apps get them only if you share or save them.

The app writes no log file and sends no reports. If you got it through Apple's TestFlight, Apple collects crash
reports, how often you use the app, your device's model and system version, and the feedback you send, and shows them to
Glide's maintainers, with your name and email address if you were invited by email. See
[TestFlight & Privacy](https://www.apple.com/legal/privacy/data/en/test-flight/).

### Tailscale (only if you have it)

If Tailscale is installed, Glide runs the local `tailscale status --json` command to show your
tailnet's devices and addresses. That reads information already on your computer; Glide sends
nothing to Tailscale for it, and does not install or configure Tailscale. When you connect over
your tailnet, the session travels through Tailscale like any other traffic you send there: directly
between your computers, or, when a direct path isn't possible, through one of Tailscale's DERP
relays or a peer relay (another device in your tailnet set up to forward traffic). Glide's own encryption still covers it end to end. Tailscale's
[privacy policy](https://tailscale.com/privacy-policy) applies to your use of Tailscale. See
[TAILSCALE.md](TAILSCALE.md).

### Meeting point (only if you set one)

To reach your computers from anywhere without Tailscale, you can give Glide the link of a meeting point: a small server
that you or somebody you know runs ([its README](../meet/README.md)). Glide has none built in, and its maintainers
run none. Without a link, nothing in this section happens. The iPhone and iPad app only connects
to computers: it asks the server while it looks for one of them, and never waits there.

You enter the link on one computer. Computers paired with it take it over the next time they are connected. A computer that is now
reachable through a server it got this way says so, with the server's name and the computer it came from, until you have
seen it, and has a button to turn it off. Off stays off until you turn it on there yourself. If you remove the computer that a server came from, that server
isn't used any more, and Glide tells you.

| What | Sent to | When | How to stop it |
|---|---|---|---|
| The server's access key, and a number for each paired computer that means nothing elsewhere | the meeting point, over HTTPS | all the time, on a computer that can be controlled; on the one you control from, while it looks for a computer | remove the link or turn it off (This computer → **From anywhere**; on Linux `glide host anywhere off`; on iPhone and iPad **Settings → From anywhere**) |
| A few empty questions, to learn its own internet address (STUN) | the address servers that the meeting point names, normally itself | at the start of each connection through it | the same |
| Both computers' addresses, also those inside your home network | the other computer, encrypted so that the server can't read them | at the start of each connection through it | the same |
| The session, end to end encrypted | the other computer directly; through the meeting point where no direct way exists | while such a session runs | the same, or end the session |

**What the server learns:** the internet addresses of your computers, when each is connected (so when it is on), which numbers belong
to one computer, which connection called which number, when and for how long. While a session goes through it, also how many bytes go which
way and when, which shows when keys are pressed, not which. It doesn't learn names, keys, addresses inside your network or anything from
the session. [The full list](design/AWAY.md#what-the-server-learns). `glide-meet` keeps none of it on
disk; somebody who runs another version could.

At home, computers still connect directly, and nothing of the session goes through the server. But a computer that can be controlled stays connected to
it, so that it can be reached.

The link is in `away.json` next to Glide's other settings, readable only by you. A server that a computer you control told this one about is in the list of
saved computers. On iPhone and iPad both files are in the app's own storage, and in the device's backup if you make one. The key in the link lets
somebody use the server, not your computers: for those they need the key of a paired device, which is never in a backup.

### Installing and updating

The install scripts (`install.sh`, `install.ps1`) and the Homebrew cask download the release from
GitHub when you run them. GitHub sees your IP address and the request, as with any download;
[GitHub's privacy statement](https://docs.github.com/site-policy/privacy-policies/github-general-privacy-statement)
applies, and Homebrew has [its own analytics policy](https://docs.brew.sh/Analytics). To avoid the
download, install from a file you already have (`install.sh --app PATH`, `install.ps1 -Zip PATH`) or
build from source.

Glide asks about new versions, and gets them, only in these cases:

| When | What it asks GitHub for |
|---|---|
| Once a day, if you answered **Yes** to *Let Glide look for new versions?* | the public list of the newest version |
| You choose to check for updates, install an update or retry either action | the list, and for an update the new version |
| A computer you paired asks this one to update itself, and you allow that here | the same |

Until you answer, nothing is sent. The request is a plain download of a public file: it has no version,
no name, no number, no cookie and nothing else about you or the computer. GitHub sees your IP address,
the time, and `Glide` as the name of the program. The list is the same for everybody.

To stop it: Settings → General → **Look for new versions once a day**, and Settings → This Computer → **Let paired
computers update Glide here**. Where something else updates Glide (the Microsoft Store, Homebrew, the
`.msi` and `.pkg` packages, your organization, a Linux package manager), Glide never asks.

### Managed mode (Glide Cloud)

Managed mode exists for organizations. It is **off** unless an administrator turns it on by
setting a `CloudURL`, with an `EnrollmentToken` for the device's first enrollment, in a macOS
configuration profile, Windows Group Policy, or the MSI's properties
([ENTERPRISE.md](ENTERPRISE.md), [DEPLOYMENT.md](DEPLOYMENT.md)). There is no built-in address, and
a user cannot turn it on: on a Mac, Glide only reads those values from a configuration profile;
on Windows only from the `Policies\Glide` registry keys, `HKLM` first, then `HKCU`. Once enrolled,
a device keeps its enrollment for that `CloudURL` and no longer needs the token.

Glide Cloud is still being built: enrollment, the device heartbeat and audit events work today;
sign-in, relayed sessions and the admin console are not finished. The list below is what Glide
sends to a service that implements all of them.

When it is on, Glide sends to the organization's Glide Cloud address over HTTPS (TLS, ended by
Cloudflare, which hosts the service; plain HTTP is accepted only for a loopback address, for
development):

- at enrollment: the device's name (the computer name unless the administrator sets one), whether
  it is a host or a viewer, its platform, OS and Glide versions, tags the administrator chose, and
  the device's public key;
- every 6 hours, and while it stays connected to the service: the OS and Glide versions, and that
  the device is online; the service records the time and the IP address it saw;
- when someone signs in to a viewer: the sign-in goes through the organization's identity provider
  (its own privacy policy applies), and the service learns the user's email, name and groups from
  it;
- during a session that the service set up (a *managed session*): the session itself, relayed as
  end-to-end encrypted data that the service cannot read. The service authorizes the viewer for
  that one session instead of a pairing, and records who, which host, when, the permissions, the
  approval, the duration and the bytes in each direction;
- during a managed session, audit events from Glide: who ended the session; error codes and short
  messages; for each clipboard transfer, also when the clipboard is typed, its direction, kind (text or image) and size, never its
  contents; for file transfers the number, the total size and, on purpose, the **names** of the files or
  of the folders they were sent in, so that the organization can see what was exchanged (it
  can turn names off with its `audit_file_names` setting). These events wait in memory until they are
  sent, and are not written to the logs. The service stores the IP
  address and country it sees with an event when Cloudflare provides them.

Direct sessions on an enrolled device (on the LAN or your tailnet, if the organization allows
them) work as above and are not relayed or audited by the service.

The service is operated by the Glide maintainers. What it stores, and for how long, is in
[ENTERPRISE.md §10](ENTERPRISE.md#10-data-the-service-keeps); audit events are kept for the
organization's `audit_retention_days`, 365 days unless it chooses otherwise.
[Cloudflare's privacy policy](https://www.cloudflare.com/privacypolicy/) covers its part. To turn managed
mode off, the administrator removes the `CloudURL` setting (removing only the `EnrollmentToken` is
not enough: an enrolled device reconnects), and revokes the device in the service (today through
its operator API; later in the admin console).

## What stays on your computer

Settings, pairings, keys and any cloud enrollment (`~/Library/Application Support/Glide` on the
Mac, `%APPDATA%\Glide` on Windows) and logs (`~/Library/Logs/glide-host.log`,
`%LOCALAPPDATA%\Glide\app.log`, `viewer.log`, `host.log` and `update.log`, each with a previous `.1` copy; the
Microsoft Store version keeps its files in its own app folder, which Windows removes with the app).
Glide never uploads logs.

If the project ever has to take an update key out of use ([design/UPDATES.md](design/UPDATES.md)), Glide notes that key
in a second place too, outside its settings: the preferences of `dev.brandino.glide.host` on the Mac,
`HKCU\Software\Glide` on Windows. It is a public key and says nothing about you.

For each computer you have paired with, the settings also hold the hardware (MAC) and IP addresses of its network
cards, to wake it. They are deleted when you remove the computer or its pairing, and never stored for sessions through
Glide Cloud.

Logs hold connection events with the other computers' names, addresses and key fingerprints, the names
of displays and sound devices, the folders Glide itself uses, and in managed mode the
address of the organization's Glide Cloud and the name and user ID of the person who connects. For a file
transfer they hold how many files there were, how large they were and why one failed, and for the clipboard the kind and
the size. While a
session is open, the controlling computer's log also gets a line about once a minute with how it is going (picture
size, frame rate, delay, lost frames, sound dropouts, and when the microphone was turned on or off), one when it ends with how long it ran and why it ended, and on
the Mac the menu commands you chose: numbers and states only, never what is on the screen, what you type, clipboard contents, file names or window titles.
Versions up to 0.9.5 did write the names of transferred files to these logs;
[Deleting the logs](#deleting-the-logs) removes them.

While Glide has fitted a PC's screen (also a Linux PC's) to the one of the computer that controls it, a file next to the settings
(`display-restore.json`) says how to put everything back: the monitors with their names and modes, and
where windows were, without their titles. Glide deletes it when that is done.

Files that you drag onto a session from a program that has no file for them (a mail, a picture in Photos, the inside
of a zip) are first written to a folder in your user account's temporary folder that only Glide uses. It is
deleted once they are sent, or at the next start if Glide ended before that.

Glide sends no crash reports. On Windows the local logs include process IDs. If something fails,
Glide can also log the thread, the kind of error, the source file and line in Glide, or a Windows
exception code and the instruction's offset within the program or library. Glide doesn't save a
memory dump. On the Mac the log may get the error message and where in the program it happened.
macOS or Windows may keep a crash report and send it to Apple or Microsoft, as your system settings say.
Notifications about files can name them; how long they stay in the
notification list is up to macOS or Windows.

[INSTALL.md](INSTALL.md#6-uninstall) says how to delete all of it.

### Deleting the logs

Quit Glide first. New logs start by themselves.

- **Mac:** delete `glide-host.log` and `glide-host.log.1` in `~/Library/Logs`:
  `rm -f ~/Library/Logs/glide-host.log ~/Library/Logs/glide-host.log.1`
- **PC:** delete the files `*.log` and `*.log.1` in `%LOCALAPPDATA%\Glide`. In PowerShell:
  `Remove-Item "$env:LOCALAPPDATA\Glide\*.log", "$env:LOCALAPPDATA\Glide\*.log.1"`

## System changes

Glide changes your system's configuration only as part of something you choose. This is what it changes, and how you are told:

| Change | When | Warning |
|---|---|---|
| Starts at login (Mac LaunchAgent or login item; Windows sign-in entry **Glide**) | you choose it in the setup window, in Windows' Settings (General: **Open Glide when I sign in**; always while **Allow this computer to be controlled** is on), or run an install script | the switch, and the note below it; macOS shows its background-item notice; `install.ps1` asks |
| Screen Recording and Accessibility permissions (Mac; macOS 27.3 and later calls the second **System & App Protection Override**) | the setup window asks | macOS's own permission prompts |
| Windows, This computer → **Repair**: adds an inbound rule *Glide* for `Glide.exe` on the host's TCP port (7421), and *Glide (reverse connect)* on 7420 while a saved computer uses reverse connect (Private and Domain), turns off the Block rule Windows created when its "allow access" prompt was dismissed, and removes Glide 0.7's rules for `glide-client.exe` and `glide-host.exe` in the same folder. Public-network rules, UDP, other blocks and policy are left alone. (Glide also checks the rules, read-only, when it starts with control allowed and tells you if other computers can't get in.) | you click the button | a confirmation naming the program and ports, then UAC |
| `install.ps1`: the same allow rules, scoped to Glide's ports, plus, if Tailscale is on a Public network, a *(Tailscale)* rule limited to the Tailscale adapter and tailnet addresses. It removes the program's Block rules and its earlier rules of the same name, and inbound rules for a same-named Glide exe in another folder (an older copy, or a second installation) | you answer yes | it asks first, then UAC |
| Removes the "downloaded from the internet" mark from Glide's own files (macOS quarantine flag, Windows Mark of the Web) | `install.sh`, the Homebrew cask and `install.ps1`, as they install | documented in [INSTALL.md](INSTALL.md); no separate prompt |
| A virtual display and display mode changes (Mac host) | during a session | on by default; the virtual display goes about 10 seconds after the session ends (on a Mac with no monitor it stays, as the only display, and you can choose to keep it always). The monitor's own mode is put back unless you chose to keep it. See [VIRTUAL_DISPLAY.md](VIRTUAL_DISPLAY.md) |
| [Hides the computer's screens](USER_GUIDE.md#hide-the-screen) and, on Mac and Windows, blocks most local keyboard and mouse input | the person who controls it chooses this in the session | On Mac and Windows the black screen says how to take it back. On Linux (Hyprland and Sway only), press any key or move the mouse. If the connection ends, Glide waits 10 seconds for the same computer to reconnect, then tries to lock this one. It keeps the screen black for up to 5 more seconds while it waits for the lock screen. |
| Locks, puts to sleep, signs out, restarts or shuts down the computer | the person who controls it chooses that in the session | that person is asked first, except for lock, and for sleep if they can wake it again |
| Permission to control *loginwindow* (Mac, Automation) | the first sign-out, restart or shutdown from a session | macOS's own permission prompt |
| Keeps the Mac awake while the host runs, and its display on during a session | while the host runs | listed in `pmset -g assertions` |

The MSI, which administrators use to deploy Glide with Intune, ConfigMgr or Group Policy, has no
dialogs. By default it adds inbound allow rules on Private and Domain networks (one rule per
network type): *Glide* for `Glide.exe` on TCP 7421, and with `REVERSECONNECT=1` (or when it
upgrades a 0.7 MSI, which always had it) *Glide (reverse connect)* on TCP 7420.
`DISABLELANMODE=1` leaves them out, and uninstalling the MSI removes them. Starting at sign-in and managed mode are off unless the administrator sets their
properties ([DEPLOYMENT.md](DEPLOYMENT.md)). The Mac `.pkg` for MDM installs the host's LaunchAgent
for all users.

## Linux (preview)

Settings, the computer's keys and the pairings are in `~/.config/glide`, readable only by you. Installing the
package changes nothing else: Glide starts at login and listens (TCP 7422) only after you run `glide host on`,
until `glide host off`.

**What is logged, and where.** The Linux host writes no log file of its own. Its messages go to your systemd
journal (`journalctl --user -u glide-host`), or to the terminal if you start `glide --host-agent` there
yourself. They say when a computer connects, pairs or disconnects, with its name, address and key fingerprint,
the size and frame rate of the picture, the sound format, when the other computer's microphone was turned on or off, and what went wrong. When something you copied
wasn't sent, they give the reason and at most its kind and size. They never say what is on the screen, what you
type, which keys were held, what the clipboard contains, or the names of files or windows.

Glide's window, and `glide connect`, which controls another computer, keep no log of their own either. Their messages go
to the terminal they were started from. Without one, the desktop may put them into the same journal. They say the same kind of things, with a summary of the picture's speed and delays, and follow the same
limits.

**How long it stays** is up to your journal's settings, not Glide's: usually until the journal reaches its size
limit (`SystemMaxUse=` in `journald.conf`; Omarchy sets 100 MB) and the oldest entries make room. If Glide
crashes, systemd may keep a crash dump, a copy of Glide's memory, which can contain part of what was on the screen or
typed; `coredumpctl list` shows them, and systemd deletes them after two weeks unless you change that.

**Deleting it.** The journal can't delete the entries of one program. This deletes all journal
entries so far, of every program: `sudo journalctl --rotate --vacuum-time=1s`

## Changes to this policy

Changes to this page are listed in [CHANGELOG.md](../CHANGELOG.md) and its history is in git.
