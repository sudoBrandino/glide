# Glide on Linux

**Preview.** On a Linux PC that runs [Omarchy](https://omarchy.org) (4.6 or later), Hyprland on an
up-to-date Arch Linux, or [GNOME or KDE Plasma](#gnome-and-kde), Glide

- lets your other computers control the PC ([how](#let-other-computers-in)), and
- controls your other computers from it ([how](#control-another-computer)).

Both have run only in a virtual machine so far, with a real Mac on the other side: not yet with a Windows PC,
and not on a real graphics card.

## Install

The releases have no finished package for Linux yet, so you build it on the PC from the latest release's
source. Rust and clang are downloaded if they are missing.

```sh
sudo pacman -S --needed git base-devel
git clone https://github.com/sudoBrandino/glide.git
cd glide
git checkout "$(git describe --tags --abbrev=0 --match 'v*' --exclude '*-*' origin/main)"
cd packaging/linux/arch
makepkg -si
```

The `git checkout` line picks the latest release. To try unfinished work on purpose, use
`git checkout main && git pull` instead of it: nobody has tested that state as a whole.

The package is called `glide-remote-desktop`. Arch's own `glide` package is something else (a media
player). Both have a program named `glide`, so pacman offers to remove that one first.

## Let other computers in

Letting others in is off after installing: nothing listens. Run these in a terminal on the PC, as yourself and
not with `sudo`.

1. **Turn it on.** This also starts Glide each time you log in.

   ```sh
   glide host on
   ```

   It prints the PC's address, such as `192.168.1.9:7422`.
2. **Open the firewall.** Omarchy blocks incoming connections. When the firewall is on, `glide host on`
   prints the command that lets Glide through, only from private networks and Tailscale. It asks for your
   password. You need it once.
3. **Pair the other computer.**

   ```sh
   glide host pair
   ```

   Then add the PC's address in Glide on the other computer and connect within 2
   minutes. That computer shows six digits. Type them on the PC, and confirm on the other computer.
   The PC doesn't show the digits itself, so pairing over the network needs
   somebody who sees both screens.
   For those 2 minutes the PC announces its name in the local network, so that a device can offer it. That
   needs Avahi (`avahi-publish-service`). Without it, only typing the address works.

After that, the paired computer connects whenever you are logged in.

| Command | What it does |
|---|---|
| `glide host` | Shows whether Glide is on, the address, and whether somebody is connected |
| `glide host on`, `glide host off` | Lets paired computers connect, or ends the connection and stops listening |
| `glide host pair` | Pairs another computer |
| `glide host paired` | Lists the paired computers |
| `glide host unpair NAME` | Removes one |
| `glide host anywhere LINK` | Lets paired computers reach this one from anywhere, through [your own small server](USER_GUIDE.md#from-anywhere-with-your-own-server) |
| `glide host anywhere`, `glide host anywhere off` | Shows which server that is, or turns it off |

From Glide 0.9.8 on, the picture travels over UDP, from this PC's port 7422, so a lost packet doesn't hold up
the ones after it. That needs no firewall rule of its own: this PC sends first, and ufw lets the answers in.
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

This needs Glide 0.9.8 or later on this PC. Files and folders go both ways, over the same encrypted
connection as the picture:

- **To this PC:** send them from the Mac or PC you sit at, as described for
  [Windows](WINDOWS_HOST.md#file-transfer). They land in the folder `Glide` in this PC's Downloads folder.
  Nothing is overwritten, every file is checked after it arrives, and Glide never opens one or makes it
  executable. Linux has no mark for downloaded files, so nothing warns you when you open one.
- **Into any folder of this PC:** copy files or folders on the Mac or PC you sit at, then paste them in the file
  manager here. Only a paste gets the contents. Needs clipboard sync, Glide 0.9.9 or later on both computers, and
  the package `fuse3`, which comes with Glide.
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

This needs a version after 0.9.8. Controllers, fingers and pens of the computer you sit at can work here as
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

### Power and hiding the screen

The computer that controls this PC can lock it, put it to sleep, log out, restart and shut it down, and make its
monitors black while it works here. [How that works](USER_GUIDE.md#wake-lock-restart-and-hide-the-screen) is the same
for every computer. On Linux:

- Only what the system allows without a password is offered. GNOME and KDE lock themselves. On other desktops, locking
  needs hyprlock, swaylock or Omarchy's own lock screen.
- **Logging out, restarting and shutting down close your programs without asking.** Unsaved work can be lost. The
  other computer says so first.
- Where this PC asks you to allow each connection, nothing of this is offered before you do.
- Hiding the screen needs Hyprland, Sway or another desktop with `wlr-gamma-control` and `ext-idle-notify`. GNOME and
  KDE don't have it, so it isn't offered there. Any key or mouse movement at this PC takes it back and locks it. A
  black monitor can't show a text that says so. While a color filter such as hyprsunset runs, it can't start: only
  one program can use the monitors' color tables.
  [More limits](USER_GUIDE.md#hide-the-screen).
- To turn it off, set `"power": {"enabled": false}` or `"privacyScreen": {"enabled": false}` in
  `~/.config/glide/host.json`. Both apply at once.

## Control another computer

This needs Glide 0.9.8 or later on this PC. Allow it on the other computer first: in Glide's settings on a
Mac or a Windows PC, or [as above](#let-other-computers-in) on Linux. Then, in a terminal here:

```sh
glide connect ADDRESS
```

The address is the other computer's name or IP address. Glide finds out by itself whether a Mac, a Windows
PC or a Linux PC answers there; add `:PORT` only if Glide uses another port there. If both computers are on Tailscale, Glide uses that by itself.

In the same network you don't need the address: start pairing on the other computer, run `glide connect` alone,
and choose from the list. This uses Avahi (`avahi-daemon` and `avahi-browse`; the package is `avahi-utils` on Debian
and Ubuntu, `avahi` on Arch).

**The first time,** let the other computer accept a new one: **Glide → Pair New Viewer…** on a Mac,
**This computer → Pair a computer** on a Windows PC, `glide host pair` on Linux. Both sides then show, or
ask for, the same six digits. Confirm only if they match.

The window belongs to the other computer: while it has the keyboard, Super+1 or Super+W go there too. Move
the mouse to the middle of the window's upper edge for the bar with the menu, full screen and close.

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
computer can be pasted on the other, text with its fonts, colors, tables and links if both have a version after 0.9.8. **Clipboard
sync** in the menu turns that off, and `--no-clipboard` for one connection. What a program copies on a computer while it is locked stays there.

**Where pasting doesn't work,** click into the field on the other computer and choose **Type the clipboard** in the menu. Glide
types the text you copied here, up to 5000 characters. Any key or click stops it. If the text has line breaks or tabs, Glide asks
first: Return can send a message or run a command. The other computer needs a version after 0.9.8, and GNOME and KDE don't take
typed text yet.

**Your microphone:** while you control another Linux computer, **Use your microphone on the other computer** in the menu lets
programs on it use the microphone here, for calls or dictation. It is off in every new session. A
microphone stays in the bar while it's on, and is red while a program there listens. Click it, or choose the
menu item again, to turn it off. It also goes off when this computer is locked or sleeps. That
needs Hyprland (Omarchy), GNOME or KDE: on other desktops Glide can't tell whether the computer is locked, so the microphone stays off. While a program listens, a notification
says so too; without a program that shows notifications with buttons (Omarchy has one) the microphone stays off. Use headphones, or the others in a call may hear themselves. Windows PCs
and Macs can't take a microphone yet.

**Files and folders:** drag them from a file manager onto the window, or copy them and choose **Files → Send
files copied here** in the menu. The other computer saves them. On a Windows PC or a Mac (macOS 15 or later) you can also
paste files you copied here straight into any folder; clipboard sync has to be on. Hyprland and Sway don't pass on drags from
programs that run under Xwayland: copy there instead. To get files, copy them there and paste them here in any
folder of the file manager, with clipboard sync on. Or press Ctrl+Alt+Shift+V: then they land in the folder `Glide` in your Downloads folder, readable only by you, and Glide
never opens them or makes them executable. Nothing is overwritten. In `~/.config/glide/config.json`, `"file_transfer": false` turns
all of this off, `"file_receive": false` only lets you send, and `"download_dir"` names another folder.

**If Glide says HOST KEY CHANGED,** the other computer isn't the one you paired. If you reinstalled Glide
there, `glide forget ADDRESS` lets you pair again. Otherwise somebody may be pretending to be it.

## GNOME and KDE

Glide also runs on GNOME and KDE Plasma 6, with their Wayland sessions. X11 sessions can't be shown.
`glide host` says so if your desktop doesn't work with Glide.

**What this was tested with:** Ubuntu 26.04 with GNOME 50.1 and with KDE Plasma 6.6, in a virtual machine and
with test programs on the other side. On Fedora 45 only GNOME 51.2, without a screen: picture, input and
clipboard. No computer with a real graphics card was tested, and no older version.

### Install it on Ubuntu or Fedora

There is no package for them yet. Build Glide on the computer from this repository's source, with a
current [Rust](https://rustup.rs):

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

**Fedora's own FFmpeg doesn't work with Glide yet:** its H.264 encoder wants the picture in another form.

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

It works as [above](#control-another-computer), with three differences on GNOME:

- The first time, GNOME asks whether Glide may take over shortcuts. Allow it, so that the Super key and
  Alt+Tab go to the other computer. **Super+Esc** gives them back to GNOME.
- What was copied on one computer can be pasted on the other as soon as Glide's window is active again: GNOME
  shows its clipboard only to the active window.
- If a password manager on this computer ends right after you copied a password, GNOME keeps the text but not the
  mark that it is a secret, and Glide sends it like any other text once its window is active. So leave the password
  manager open, or turn **Clipboard sync** off.

## Update

```sh
cd glide
git fetch --tags
git checkout "$(git describe --tags --abbrev=0 --match 'v*' --exclude '*-*' origin/main)"
cd packaging/linux/arch
makepkg -si
```

Your package manager installs new versions, so Glide doesn't look for any itself. `glide update` says which
version you have, and a computer that controls this one can't update it.

A host that is running keeps the old version until you log in again or run
`systemctl --user try-restart glide-host`, which ends the current connection.

**When a system update stops** with *breaks dependency 'libavcodec.so=…' required by
glide-remote-desktop*, Arch has a new FFmpeg and Glide has to be built again for it. Remove Glide,
update, and install it again. The settings, the pairings and the switch stay as they are:

```sh
sudo pacman -R glide-remote-desktop
# update the system, then in glide/packaging/linux/arch:
makepkg -sif
```

## Remove

```sh
glide host off
sudo pacman -Rs glide-remote-desktop
rm -r ~/.config/glide     # optional: also forget the settings, this PC's key and the pairings
```

The firewall rules stay. `sudo ufw status numbered` lists them with the comment *Glide*, and
`sudo ufw delete NUMBER` removes one.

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
  it that the PC is locked, and [power commands and hiding the screen](#power-and-hiding-the-screen).
- **Not yet:** the graphics card's video encoder (the processor encodes the picture, as H.264), sharp
  text mode, and X11.
- **The mouse pointer** moves without the picture's delay, except over apps that draw a pointer of their
  own (some games and design programs) and with a Hyprcursor-only theme: there it is part of the picture.
- **After a restart** nobody can connect until someone has unlocked the disk and logged in at the PC.
- **Passwords you copy** are kept from the other computer only when the password manager marks them as
  secret.
- **On GNOME,** if Glide is stopped by force while a password from the other computer is on the clipboard, it
  stays there until something else is copied.

When it controls another computer:

- **Works:** picture, keyboard, mouse and cursor, game controllers, touch and pen, sound, clipboard, files, choosing the display or
  [showing all of them](USER_GUIDE.md#every-display-at-once), full screen,
  reconnecting by itself, waking a computer that sleeps, power commands, hiding its screen, and saying so while the other computer shows its lock screen or a prompt that can't be
  answered from here.
- **The picture** is decoded by the graphics card if it can, which hasn't been tested on a real one yet.
  Without that, the processor does it, and Glide asks for at most 1920 pixels across and 60 frames a second.
- **Not yet:** a list of your computers and a settings window, sharp text mode, the relative mouse for games,
  security keys and USB devices.
- **After you close the window,** Glide keeps running as long as what you copied on the other computer is on
  the clipboard: on Wayland it would be gone otherwise. Ctrl+C in the terminal ends it.
