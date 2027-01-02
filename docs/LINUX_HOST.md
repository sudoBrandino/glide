# Glide on Linux

**Preview.** On a Linux PC that runs [Omarchy](https://omarchy.org) (4.6 or later), Hyprland on an
up-to-date Arch Linux, or [GNOME or KDE Plasma](#gnome-and-kde), Glide

- lets your other computers control the PC ([how](#let-other-computers-in)), and
- controls your other computers from it ([how](#control-another-computer)).

Both have run only in a virtual machine so far, with a real Mac on the other side: not yet with a Windows PC,
and not on a real graphics card.

## Install

There is a package for x86_64 PCs. Run this in a terminal, as yourself and not with `sudo`:

```sh
curl -fsSL https://raw.githubusercontent.com/sudoBrandino/glide/main/install.sh | bash
```

It downloads the package from the latest release, checks it against the release's `SHA256SUMS`, and hands
it to pacman, apt or dnf, which asks for your password and shows what it will do before it does it. Nothing
starts and nothing listens after that.

| System | Package | Tried with |
|---|---|---|
| Omarchy 4.6 or later, Arch Linux | `Glide-X.Y.Z-arch-linux-x64.pkg.tar.zst` | installing, starting and using it |
| Ubuntu 24.04 and 26.04, Debian 13 | `Glide-X.Y.Z-linux-x64.deb` | installing, starting and removing it |
| Fedora 44 and 45 | `Glide-X.Y.Z-linux-x64.rpm` | installing, starting and removing it |

Each release is checked that way on each of these systems. For the desktop versions tried as host and
viewer, see [GNOME and KDE](#gnome-and-kde).

By hand, it is the same three steps. Download the package for your system and `SHA256SUMS` from
[the latest release](https://github.com/sudoBrandino/glide/releases/latest) into the same folder, then there:

```sh
sha256sum -c SHA256SUMS --ignore-missing
sudo pacman -U ./Glide-*-arch-linux-x64.pkg.tar.zst   # Omarchy, Arch
sudo apt install ./Glide-*-linux-x64.deb              # Ubuntu, Debian
sudo dnf install ./Glide-*-linux-x64.rpm              # Fedora
```

The package is called `glide-remote-desktop`. Arch's own `glide` package is something else (a media
player). Both have a program named `glide`, so pacman offers to remove that one first.

### Fedora and H.264

Glide sends and shows H.264 video. Fedora's own FFmpeg does that with a small extra package, `openh264`, which
comes from Cisco and is installed along with Glide. If it is missing, Glide says so when you connect, and on the
page **This computer**. Then run this, and sign out and in again:

```sh
sudo dnf install openh264
```

The FFmpeg of [RPM Fusion](https://rpmfusion.org) works too, and encodes with less data for the same picture.

## Let other computers in

The first time you install Glide, the host is off. Installing it again keeps your settings.

Open **Glide** from the launcher and choose **Set up this computer** or **This computer**.

1. Turn on **Allow this computer to be controlled**. This also starts it each time you log in.
2. If the page says that other computers may not get through yet, choose **Allow Glide…**. Glide shows what it
   will allow (only private networks and Tailscale), and your computer asks for your password. You need it once.
   Glide can't see the firewall's rules, so the page also says it when you allowed Glide in a terminal, until the
   first computer has connected. If a computer still doesn't get in after you changed the firewall yourself,
   run the command that `glide host on` prints.
3. Choose **Pair a computer**. In Glide on the other computer, add the address the page shows and connect within
   2 minutes. That computer shows six digits. Type them here, and confirm on the other computer.

This computer doesn't show the digits itself, so pairing over the network needs somebody who sees both
screens. After that, the paired computer connects whenever you are logged in. Closing the window changes nothing
of this.

### In a terminal

The same without the window. Run these on the PC, as yourself and not with `sudo`.

1. **Turn it on.** This also starts Glide each time you log in.

   ```sh
   glide host on
   ```

   It prints the PC's address, such as `192.168.1.9:7422`.
2. **Open the firewall.** Omarchy blocks incoming connections, and so do some others. When the firewall (ufw or
   firewalld) is on and may block Glide, `glide host on` prints the command that lets Glide through, only from
   private networks and Tailscale. It asks for your password. You need it once.

   The button in the window does the same with a small script of the package,
   `/usr/lib/glide/allow-firewall`. Only that script runs as administrator, never Glide itself. It takes
   nothing but the port, and asks for the password every time.
3. **Pair the other computer.**

   ```sh
   glide host pair
   ```

   Then add the PC's address in Glide on the other computer and connect within 2
   minutes. That computer shows six digits. Type them on the PC, and confirm on the other computer.
   For those 2 minutes the PC announces its name in the local network, so that a device can offer it. That
   needs Avahi, which comes with the packages for Ubuntu, Debian and Fedora. On Arch, install `avahi` and turn it on:
   `sudo systemctl enable --now avahi-daemon`. Without it, only typing the address works.

| Command | What it does |
|---|---|
| `glide host` | Shows whether Glide is on, the address, and whether somebody is connected |
| `glide host on`, `glide host off` | Lets paired computers connect, or ends the connection and stops listening |
| `glide host pair` | Pairs another computer |
| `glide host paired` | Lists the paired computers |
| `glide host unpair NAME` | Removes one |
| `glide host files on`, `glide host files off` | Lets paired computers open this PC's folders [in a window](USER_GUIDE.md#files-window), or not |
| `glide host anywhere LINK` | Lets paired computers reach this one from anywhere, through [your own small server](USER_GUIDE.md#from-anywhere-with-your-own-server) |
| `glide host anywhere`, `glide host anywhere off` | Shows which server that is, or turns it off |

If two users on this PC want to run hosts at the same time, they need different ports.
The second user can set `"port": 7423` at the top level of their `~/.config/glide/host.json`
and run `systemctl --user restart glide-host`.

The picture travels over UDP, from this PC's port (7422 by default), so a lost packet doesn't hold up
the ones after it. That needs no firewall rule of its own: this PC sends first, and the firewall lets the answers in.
Where UDP doesn't get through, the picture uses the TCP connection. To keep everything on TCP, set
`"udp": {"enabled": false}` in `~/.config/glide/host.json` and restart the host with
`systemctl --user try-restart glide-host`.

Settings, keys and pairings are in `~/.config/glide`, readable only by you. The log is
`journalctl --user -u glide-host`; [what it contains and how to delete it](PRIVACY.md#linux-preview).

### A screen that fits yours

When another computer connects, Hyprland gets an extra screen without a monitor, exactly as large as the
other computer's and with its text size. Your workspaces move there, and back when the other computer leaves.
The monitor itself isn't changed: meanwhile it shows an empty workspace called *Glide*. This also works on a
computer without any monitor.

- It needs Hyprland 0.55 or later with its Lua configuration, as Omarchy has it, and this version of Glide on
  both computers.
- It doesn't happen while somebody uses this PC, and when the other computer may only watch.
- **When you sit down at this PC** during a session and use its mouse or keyboard for a moment, your workspaces
  come back to the monitor. The session goes on.
- To choose another text size or none of it, use the display mode in the menu of the other computer. To turn it
  off here, set `"display": {"mode": "manual"}` in `~/.config/glide/host.json` and restart the host with
  `systemctl --user try-restart glide-host`. A PC without a monitor gets its screen anyway.

### Files

This needs Glide 1.0 or later on this PC. Files and folders go both ways, over the same encrypted
connection as the picture:

- **To this PC:** send them from the Mac or PC you sit at, as described for
  [Windows](WINDOWS_HOST.md#file-transfer). They land in the folder `Glide` in this PC's Downloads folder.
  Nothing is overwritten, every file is checked after it arrives, and Glide never opens one or makes it
  executable. Linux has no mark for downloaded files, so nothing warns you when you open one.
- **Into any folder of this PC:** copy files or folders on the Mac or PC you sit at, then paste them in the file
  manager here. Only a paste gets the contents. Needs clipboard sync, Glide 1.0 or later on both computers, and
  the package `fuse3`, which comes with Glide. Not on GNOME, which doesn't let Glide do that: send the files there
  instead.
- **From this PC:** copy them in the file manager here, then paste them on a Mac (macOS 15 or later) or a Windows PC
  in any folder.
- **In a window on a Mac:** paired computers can open the folders of this PC without its screen, get files and put files
  there. A notification says who does, with a button to disconnect them (`notify-send` from `libnotify` shows it). Turn
  it off with `glide host files off`. [More](USER_GUIDE.md#files-window).
- **While this PC is locked,** nobody can fetch or paste the files copied here, whenever they were copied. A file
  that is on its way then still arrives, the next one isn't started. Text and pictures that a program copies
  here meanwhile aren't sent either, also not after unlocking. On other desktops than Hyprland, GNOME and KDE,
  Glide can't tell that the screen is locked.
- **To turn it off,** or to choose another folder, edit `~/.config/glide/host.json` and restart the host with
  `systemctl --user try-restart glide-host`: `"files": {"enabled": false}`, `"files": {"receive": false}` to
  send only, `"files": {"downloadDir": "~/Received"}`.

### Game controllers, touch and pen

This needs Glide 1.0 or later. Controllers, fingers and pens of the computer you sit at can work here as
what they are. On GNOME and KDE fingers do that by themselves. For the rest, Linux asks for root at first: until you
allow it, controllers do nothing here, and pens (and fingers on Hyprland) work as a mouse. To allow it, run this
once:

```sh
sudo modprobe uinput && echo 'KERNEL=="uinput", SUBSYSTEM=="misc", TAG+="uaccess", OPTIONS+="static_node=uinput"' | sudo tee /etc/udev/rules.d/70-glide-uinput.rules && sudo udevadm control --reload && sudo udevadm trigger --name-match=uinput
```

Then connect again.

**What this allows:** every program of the person signed in at this PC's screen can then act as a keyboard, mouse or
controller, not only Glide. Leave it out if you run programs you don't trust. To take it back, delete
`/etc/udev/rules.d/70-glide-uinput.rules` and restart the PC.

While another user is at this PC's screen, Glide sends nothing to these devices. On GNOME the pen works only if this
PC has a single display; otherwise it is a mouse. The same goes for touch and pen on other desktops than Hyprland,
GNOME and KDE.
[What works with which computer](USER_GUIDE.md#game-controllers-touch-and-pen).

### After a restart

Glide starts with your desktop. So after a restart nobody can connect until

1. the disk is unlocked, if it is encrypted, and
2. somebody is signed in.

Both happen at the PC itself: Glide doesn't run yet and can't show either screen. `glide host` and the page **This
computer** say which of the two your PC asks for, as far as Glide can tell without administrator rights.

**What we recommend:** don't shut the PC down when you leave, let it sleep. After sleep everything is as it was,
nobody has to type a disk password, and the lock screen can be unlocked from the other computer. Glide can
[wake a sleeping PC](USER_GUIDE.md#wake-a-sleeping-computer) over the network if its network card and its firmware
(BIOS) settings allow that. Try it once before you rely on it.

Two other ways exist. Both give up protection, so Glide doesn't set them up for you:

| Way | What it gives up |
|---|---|
| **The disk unlocks by itself:** the security chip (TPM) does it, or on Omarchy **Setup → Security → Passwordless Login** | Whoever takes the whole PC can start it up to the sign-in screen, or to your desktop if it also signs in by itself. With Omarchy's switch the key lies on the disk's unencrypted part, so whoever has the PC can read everything on it. Omarchy doesn't lock after sleep any more either |
| **The PC signs you in by itself** (automatic login) | **Your desktop is open to anyone who sits at the PC after a restart,** with your files and everything you are signed in to. We don't recommend it as a way to reach your PC, unless nobody else can get to it |

Omarchy signs you in by itself when the disk is encrypted, because the disk password already was the question. That is
fine as long as the disk asks for it.

If the PC has to restart while you are away, and its disk is encrypted, Debian, Ubuntu and Arch can also ask for
the disk password over SSH (`dropbear-initramfs`, or a hook for `mkinitcpio`). That takes some knowledge, and it only
unlocks the disk: somebody still has to sign in.

### Power and hiding the screen

The computer that controls this PC can lock it, put it to sleep, log out, restart and shut it down.
The [user guide](USER_GUIDE.md#wake-lock-restart-and-hide-the-screen) explains how.

- Only what the system allows without a password is offered. GNOME and KDE lock themselves. On other desktops, locking
  needs hyprlock, swaylock or Omarchy's own lock screen. If you gave hyprlock a grace period, moving the mouse during
  it opens the desktop without a password, also after a hidden screen.
- **Logging out, restarting and shutting down close your programs without asking.** Unsaved work can be lost. The
  other computer says so first.
- Where this PC asks you to allow each connection, nothing of this is offered before you do.
- Glide supports **hiding the screen** only on Hyprland and Sway. It needs `wlr-gamma-control` and `ext-idle-notify`.
  A color filter such as hyprsunset can prevent it from starting because only one program can use the monitors'
  color tables at a time.
- The black screen can't show instructions. Press any key or move the mouse at this PC to take it back. Glide tries
  to lock the PC and keeps the screen black while it waits for the lock screen, up to 5 seconds.
  [What can still show](USER_GUIDE.md#hide-the-screen).
- To turn it off, use the two switches under **This computer** in Glide's window, or set `"power": {"enabled": false}` or
  `"privacyScreen": {"enabled": false}` in `~/.config/glide/host.json`. Both apply at once.

## Control another computer

Allow it on the other computer first: in Glide's settings on a Mac or a Windows PC, or
[as above](#let-other-computers-in) on Linux. Then open **Glide** from the launcher here (from Glide 1.0 on)
and choose **Add computer**. A computer in the same network that waits to be paired shows up there ([needs Avahi](#in-a-terminal)); for any other,
enter its address. Choose **Add and connect** to start now or **Add only** to save it for later.
If both are on the same Tailscale network, it is already in the list. Enter or a double-click
connects; each computer gets a window of its own. If two entries are the same computer, their menu (right-click)
offers to combine them. **Settings** is on the same window and in the menu of each connection, and changes hold
at once where they can.

The same works from a terminal:

```sh
glide connect ADDRESS
```

The address is the other computer's name or IP address. Glide finds out by itself whether a Mac, a Windows
PC or a Linux PC answers there; add `:PORT` only if Glide uses another port there. If both computers are on Tailscale, Glide uses that by itself.

In the same network you don't need the address: start pairing on the other computer, run `glide connect` alone,
and choose from the list. This uses Avahi, too ([above](#in-a-terminal)).

**The first time**, start pairing on the other computer with **Settings → This Computer → Pair New Viewer…** on a Mac
or **This computer → Pair a computer** on Windows or Linux (or `glide host pair` on Linux). If you saved the computer
without connecting, choose **Pair** in the list here. Compare the six digits with those on the Mac, or type them on
the Windows or Linux host. Confirm only if the codes match or the host accepts the code.

The window belongs to the other computer: while it has the keyboard, Super+1 or Super+W go there too. Move
the mouse to the middle of the window's upper edge for the bar with the menu, full screen and close.
Under **Picture**, [Video bitrate per display](USER_GUIDE.md#choosing-between-responsiveness-and-detail)
works with software or hardware decoding. **Automatic** lets the host choose. **Stream resolution**
is available with hardware decoding.

| Keys | What they do |
|---|---|
| Ctrl+Alt+Shift+K | Hand the keyboard back to this PC, or take it again |
| Ctrl+Alt+Shift+Space | Open the menu |
| Ctrl+Alt+Shift+F | Full screen |
| Ctrl+Alt+Shift+A | Sound off or on |
| Ctrl+Alt+Shift+H | Show frame rate, bandwidth and delays |
| Ctrl+Alt+Shift+← or → | Show another of its displays |
| Ctrl+Alt+Shift+V | Get the files copied on the other computer |
| Ctrl+Alt+Shift+X | Cancel a file transfer |

On a Mac, Ctrl acts as Command, so Ctrl+C copies as usual. The menu turns that off. What you copy on one
computer can be pasted on the other, text with its fonts, colors, tables and links if both have Glide 1.0 or later. **Clipboard
sync** in the menu turns that off, and `--no-clipboard` for one connection. What a program copies on a computer while it is locked stays there.

**Where pasting doesn't work,** click into the field on the other computer and choose **Type the clipboard** in the menu. Glide
types the text you copied here, up to 5000 characters. Any key or click stops it. If the text has line breaks or tabs, Glide asks
first because Return can send a message or run a command. The other computer must support typed text.
A Linux host skips characters its keyboard layout can’t type, such as ä on a US keyboard. If that happens,
Glide asks you to compare the typed text with the original.

**Your microphone:** while you control another Linux computer, **Use your microphone on the other computer** in the menu lets
programs on it use the microphone here, for calls or dictation. It is off in every new session. A
microphone stays in the bar while it's on, and is red while a program there listens. Click it, or choose the
menu item again, to turn it off. It also goes off when this computer is locked or sleeps. That
needs Hyprland (Omarchy), GNOME or KDE: on other desktops Glide can't tell whether the computer is locked, so the microphone stays off. While a program listens, a notification
says so too; without a program that shows notifications with buttons (Omarchy has one) the microphone stays off. Use headphones, or the others in a call may hear themselves. Windows PCs
and Macs can't take a microphone yet.

**Files and folders:** drag them from a file manager onto the window, or copy them and choose **Files → Send
files copied here to …** in the menu. The other computer saves them. On a Windows PC or a Mac (macOS 15 or later) you can also
paste files you copied here straight into any folder; clipboard sync has to be on. Hyprland and Sway don't pass on drags from
programs that run under Xwayland: copy there instead. To get files, copy them there and paste them here in any
folder of the file manager, with clipboard sync on (not on GNOME). Or press Ctrl+Alt+Shift+V: then they land in the folder `Glide` in your Downloads folder, readable only by you, and Glide
never opens them or makes them executable. Nothing is overwritten. In `~/.config/glide/config.json`, `"file_transfer": false` turns
all of this off, `"file_receive": false` only lets you send, and `"download_dir"` names another folder.

**If Glide says HOST KEY CHANGED,** the other computer isn't the one you paired. If you reinstalled Glide
there, `glide forget ADDRESS` lets you pair again. Otherwise somebody may be pretending to be it.

## GNOME and KDE

Glide also runs on GNOME and KDE Plasma with their Wayland sessions. X11 sessions can't be shown.
`glide host` says so if your desktop doesn't work with Glide.

KDE Plasma 5.27 on Ubuntu 24.04 and Plasma 6.3 on Debian 13 were tried in virtual machines without a
graphics card, as host and as viewer. Clipboard sharing and copied files work on both. Files dragged from
Dolphin can get lost if you let go the moment they reach Glide's window, on Plasma 5.27 more often: hold them
there briefly.

GNOME 50.1 and KDE Plasma 6.6 on Ubuntu 26.04 and Plasma 6.8 on Fedora 45 were tried in virtual machines
with test programs on the other side. On Fedora 45 with GNOME 51.2, only picture, input and clipboard were
tested, without a screen. None of these tests used a real graphics card.

### Build it on Ubuntu or Fedora

From Glide 1.0 on, there is [a package](#install) for them. To build Glide on the computer from this repository's source
instead, you need a current [Rust](https://rustup.rs):

```sh
# Ubuntu 26.04
sudo apt install git clang pkg-config libavcodec-dev libavutil-dev libswscale-dev libpipewire-0.3-dev libxkbcommon-dev libdbus-1-dev
# Fedora 45
sudo dnf install git clang pkgconf libavcodec-free-devel libavutil-free-devel libswscale-free-devel pipewire-devel libxkbcommon-devel dbus-devel

git clone https://github.com/sudoBrandino/glide.git
cd glide
cargo build --release --locked --features linux-desktop --bin Glide --manifest-path windows/Cargo.toml
sudo install -Dm755 windows/target/release/Glide /usr/bin/glide
sudo install -Dm644 packaging/linux/glide-host.service -t /usr/lib/systemd/user
sudo install -Dm644 packaging/linux/dev.brandino.glide.desktop -t /usr/share/applications
```

On Fedora, H.264 needs [one more package](#fedora-and-h264).

Then log out and in once. KDE lets a program show and control the screen without a question only if its launcher
entry, the last of those files, says so. The entry names `/usr/bin/glide`, so Glide has to be there.

After that, [let other computers in](#let-other-computers-in) as on Omarchy.

### What each desktop allows

| | KDE Plasma | GNOME |
|---|---|---|
| Asks at the computer before each connection | no | no |
| Fingers | yes | yes |
| Pen, [once allowed](#game-controllers-touch-and-pen) | yes | with a single display; otherwise as a mouse |
| Game controllers, once allowed | yes | yes |
| A screen that fits the other computer | not yet | not yet |
| Shows that somebody is connected | no | an orange button in the top bar, which [stops Glide](#stop-it-at-the-computer) |
| Locked | shown, and you can unlock it from the other computer | not shown, and no sound: it goes on when somebody unlocks it at the computer |
| The screen went dark, without a lock | comes back when you connect | comes back when you connect |
| Restarted, nobody signed in yet | can't be reached | can't be reached |

**KDE without the launcher entry, and other Wayland desktops:** there Glide uses the desktop's own question
for sharing the screen, if it has one. When the first computer connects, somebody at this one has to choose the
display and allow the control. Until then nothing goes in or out: no picture, input, sound, clipboard or files. The
same holds as soon as the desktop ends the sharing. Glide remembers the answer, also after a restart of the host, but
the desktop can ask again, for example when a monitor was changed. Fingers and a pen arrive as a mouse there, and game
controllers don't work, because the question is only about mouse and keyboard. Whoever may only watch gets no files,
and the file window works only while the screen is open and somebody has allowed the control. If the desktop doesn't say whether it
is locked, Glide sends no sound, clipboard or files from this computer. That is so on a desktop without GNOME's or KDE's
screen lock if there is no logind (systemd or elogind), if you are logged in to two graphical sessions at once, or if the
desktop was started from a text console and logind still lists that login as text. The clipboard isn't shared there if
the desktop keeps it from programs in the background. So that way isn't for a computer you reach while nobody is there. `glide host off`
forgets the answer.

### Stop it at the computer

On GNOME, the orange button in the top bar (**Stop Screen Sharing**) ends the connection. After that nobody can connect,
because the other computer would otherwise be back a few seconds later. It says that this one is paused. Allow it
again in one of these ways:

- with **Allow again** in the notification that Glide shows,
- with `glide host on` in a terminal, or
- by signing out and in again.

After a restart of the computer it is allowed again too, also with automatic sign-in.

`glide host` says when Glide is stopped. A lock, a dark screen or a changed monitor doesn't stop it.

**From the other computer, leave that button alone:** it shuts you out, and only somebody at this computer can let you
in again.

On KDE, end a connection with `glide host off`.

### A GNOME computer that you reach while nobody is there

GNOME shares nothing while it is locked. Glide keeps it from locking by itself while you are connected, but not
in between: that ends with the connection, and 15 seconds after the other computer fell silent. You can still
lock it by hand at any time. So turn off **Settings → Privacy & Security → Screen Lock → Automatic Screen Lock**.

After a restart, somebody has to sign in first, on every desktop. To avoid that, turn on **Automatic Login** in
**Settings → System → Users** (on KDE: **System Settings → Login Screen**). An encrypted disk still asks for its
password first.

**Both make the computer less safe:** anybody who stands in front of it can use it, with your files and
accounts. Do this only where you trust everybody who can reach it. Glide never changes these settings.

### Controlling another computer from GNOME or KDE

It works as [above](#control-another-computer), with four differences on GNOME:

- The first time, GNOME asks whether Glide may take over shortcuts. Allow it, so that the Super key and
  Alt+Tab go to the other computer. **Super+Esc** gives them back to GNOME.
- What was copied on one computer can be pasted on the other as soon as Glide's window is active again: GNOME
  shows its clipboard only to the active window.
- Files copied on the other computer can't be pasted in the file manager here. Press Ctrl+Alt+Shift+V instead: they
  land in the folder `Glide` in your Downloads folder.
- If a password manager on this computer ends right after you copied a password, GNOME keeps the text but not the
  mark that it is a secret, and Glide sends it like any other text once its window is active. So leave the password
  manager open, or turn **Clipboard sync** off.

KDE Plasma loses that mark in the same way, whether it runs on this computer or on the one you control. There Glide sends the
text at once.

## Update

Glide never looks for updates itself. The [releases page](https://github.com/sudoBrandino/glide/releases)
has them, and with a GitHub account, **Watch → Custom → Releases** there sends you a message for each one. To
update, run the same command as for [installing](#install). If you have the latest
release, it says so and changes nothing. `glide update` says which version you have. A computer that controls this one can't update it.

A host that is running goes on with the old version while somebody is connected, pairs, copies files or has hidden the
screen. Once that is over and the package manager is done, it starts again with the new version by itself, within
about half a minute, and the other computers connect again without a new code. Some versions of KDE show the screen
only to the new version: whoever connects in that half minute gets the picture once the host has started again. Until
then `glide host` says that it still runs the old version. To do it right away, run
`systemctl --user try-restart glide-host`, which ends the current connection. A host that you started yourself in a
terminal (`glide --host-agent`) keeps the old version until you end it. So does an open Glide window until you close
it: it says so.

### When a system update stops

This is about Omarchy and Arch. The packages for the other systems work with several versions of FFmpeg.

Each Arch package is built for one version of FFmpeg, which changes about once a year. If your system is about
to get the next one, pacman stops the whole update instead of leaving you a Glide that doesn't start:

```
error: failed to prepare transaction (could not satisfy dependencies)
:: installing ffmpeg (…) breaks dependency 'libavcodec.so=63-64' required by glide-remote-desktop
```

Nothing has changed at that point, and Glide keeps working. Either wait with the update until there is a newer
Glide, or remove Glide, update, and install it again. Your settings and pairings stay, and so does the switch
that lets other computers in:

```sh
sudo pacman -R glide-remote-desktop
sudo pacman -Syu
```

On Omarchy, use its own update instead of the second line. Then install Glide as [above](#install). If there is
no Glide for your FFmpeg yet, `install.sh` tells you, and you can [build it yourself](#build-it-yourself). Don't
remove Glide while you are connected to this PC with it: the connection ends, and you need somebody at the
PC to go on.

## Build it yourself

On Omarchy and Arch, for a release without a finished package (before 1.0), or an FFmpeg that no release fits
yet. Rust and clang are downloaded if they are missing.

```sh
sudo pacman -S --needed git base-devel
git clone https://github.com/sudoBrandino/glide.git
cd glide
git checkout "$(git describe --tags --abbrev=0 --match 'v*' --exclude '*-*' origin/main)"
cd packaging/linux/arch
makepkg -si
```

The `git checkout` line picks the latest release. For a newer one later, run `git fetch --tags` and then the last
three lines again; to build the same one again for a new FFmpeg, `makepkg -sif`. To try unfinished work on
purpose, use `git checkout main && git pull` instead of the `git checkout` line: nobody has tested that state
as a whole.

## Remove

Removing the package ends all users' connections, closes Glide windows and stops hosts, including
those started by hand with `glide --host-agent`. It leaves received files, settings, keys and pairings
in place. If you leave the host on, it starts at your next sign-in after you install Glide again.
Run `glide host off` before removal to keep it off.

```sh
glide host off            # optional
sudo pacman -Rs glide-remote-desktop    # Ubuntu, Debian: sudo apt purge …; Fedora: sudo dnf remove …
rm -r ~/.config/glide     # optional: also forget the settings, this PC's keys and the pairings
```

From the next version the host keeps
`glide-mldsa65-host-<hash>.key` in `~/.config/glide`. The viewer keeps
`glide-mldsa65-viewer-<hash>.key` there too, or in `$XDG_CONFIG_HOME/glide` if set.
Each name uses the SHA-256 hash of the corresponding public X25519 key. Deleting the
settings folder removes the keys in it.

The firewall rules stay, also after the package is gone: one for each private network, six in all.
`sudo ufw status` lists them with the comment *Glide*. This takes them out again, whether the button in the
window or the command added them (with another number, if you changed the port):

```sh
for net in 10.0.0.0/8 172.16.0.0/12 192.168.0.0/16 100.64.0.0/10 fe80::/10 fc00::/7; do
    sudo ufw delete allow proto tcp from $net to any port 7422; done
```

With firewalld (Fedora), `sudo firewall-cmd --list-all-zones` lists them as rich rules with the port 7422, and
this takes them out of all zones:

```sh
for net in 10.0.0.0/8 172.16.0.0/12 192.168.0.0/16 100.64.0.0/10 fe80::/10 fc00::/7; do
    case $net in *:*) f=ipv6 ;; *) f=ipv4 ;; esac
    for zone in $(firewall-cmd --get-zones); do sudo firewall-cmd -q --permanent --zone=$zone \
        --remove-rich-rule="rule family=$f source address=$net port port=7422 protocol=tcp accept"; done; done
sudo firewall-cmd --reload
```

If you keep Glide, delete `~/.config/glide/firewall-allowed` too. Then the window offers to allow it again.

## What works, and what doesn't yet

When this PC is controlled:

- **The other computer's microphone:** whoever controls this PC can let its programs use theirs. It
  appears in the sound settings under the other computer's name while it's on, and most programs take it
  by themselves. A notification says so for as long, with a button to turn it off. Without a program that shows notifications
  with buttons (Omarchy has one) it stays off. Where this PC asks you first who may control it, the microphone
  needs that permission too.
- **Works:** picture, keyboard, mouse and cursor, clipboard, files, the PC's sound,
  [game controllers, touch and pen](#game-controllers-touch-and-pen) once you allow them, choosing which monitor the
  other computer sees or [showing all of them](USER_GUIDE.md#every-display-at-once), a screen that fits it, showing
  it that the PC is locked, and [power commands](#power-and-hiding-the-screen). On Hyprland and Sway you can also
  hide the PC's screen.
- **Not yet:** the graphics card's video encoder (the processor encodes the picture, as H.264), sharp
  text mode, and X11.
- **The mouse pointer** moves without the picture's delay, except over apps that draw a pointer of their
  own (some games and design programs) and with a Hyprcursor-only theme: there it is part of the picture.
- **After a restart** nobody can connect until somebody is signed in at the PC ([more](#after-a-restart)).
- **Passwords you copy** are kept from the other computer only when the password manager marks them as
  secret. KDE Plasma loses that mark when the password manager closes: leave it open, or turn **Clipboard sync** off.
- **On GNOME,** if Glide is stopped by force while a password from the other computer is on the clipboard, it
  stays there until something else is copied.

When it controls another computer:

- **Works:** picture, keyboard, mouse and cursor, game controllers, touch and pen, sound, clipboard, files, choosing the display or
  [showing all of them](USER_GUIDE.md#every-display-at-once), full screen,
  reconnecting by itself, waking a computer that sleeps, power commands, hiding its screen, and saying so while the other computer shows its lock screen or a prompt that can't be
  answered from here.
- **The picture** is decoded by the graphics card if it can, which hasn't been tested on a real one yet.
  Without that, the processor does it, and Glide asks for at most 1920 pixels across and 60 frames a second.
- **Not yet:** typing Chinese, Japanese or Korean in Glide's own fields, screen readers, sharp text mode, the relative
  mouse for games, security keys and USB devices.
- **After you close the window,** Glide keeps running as long as what you copied on the other computer is on
  the clipboard: on Wayland it would be gone otherwise. Ctrl+C in the terminal ends it.
