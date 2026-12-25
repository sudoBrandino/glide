# Glide on Linux

**Preview.** On a Linux PC that runs [Omarchy](https://omarchy.org) (4.6 or later), or Hyprland on an
up-to-date Arch Linux, Glide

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

   Then add the PC's address, with `:7422`, in Glide on the other computer and connect within 2
   minutes. That computer shows six digits. Type them on the PC, and confirm on the other computer.
   The PC doesn't show the digits itself, so pairing over the network needs
   somebody who sees both screens.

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
- **From this PC:** copy them in the file manager here, then paste them on a Windows PC, or press ⌃⌥⇧V on a Mac.
- **In a window on a Mac:** paired computers can open the folders of this PC without its screen, get files and put files
  there. A notification says who does, with a button to disconnect them (`notify-send` from `libnotify` shows it). Turn
  it off with `glide host files off`. [More](USER_GUIDE.md#files-window).
- **While this PC is locked,** nobody can fetch or paste the files copied here, whenever they were copied. A file
  that is on its way then still arrives, the next one isn't started. Text and pictures that a program copies
  here meanwhile aren't sent either, also not after unlocking. On other desktops than Hyprland, Glide can't
  tell that the screen is locked.
- **To turn it off,** or to choose another folder, edit `~/.config/glide/host.json` and restart the host with
  `systemctl --user try-restart glide-host`: `"files": {"enabled": false}`, `"files": {"receive": false}` to
  send only, `"files": {"downloadDir": "~/Received"}`.

### Game controllers, touch and pen

This needs a version after 0.9.8. Controllers, fingers and pens of the computer you sit at can work here as
what they are. Linux allows that only to root at first, so until you allow it, controllers do nothing here, and
fingers and pens work as a mouse. To allow it, run this once:

```sh
sudo modprobe uinput && echo 'KERNEL=="uinput", SUBSYSTEM=="misc", TAG+="uaccess", OPTIONS+="static_node=uinput"' | sudo tee /etc/udev/rules.d/70-glide-uinput.rules && sudo udevadm control --reload && sudo udevadm trigger --name-match=uinput
```

Then connect again.

**What this allows:** every program of the person signed in at this PC's screen can then act as a keyboard, mouse or
controller, not only Glide. Leave it out if you run programs you don't trust. To take it back, delete
`/etc/udev/rules.d/70-glide-uinput.rules` and restart the PC.

While another user is at this PC's screen, Glide sends nothing to these devices. On other desktops than Hyprland,
touch and pen work only if this PC has a single display.
[What works with which computer](USER_GUIDE.md#game-controllers-touch-and-pen).

## Control another computer

This needs Glide 0.9.8 or later on this PC. Allow it on the other computer first: in Glide's settings on a
Mac or a Windows PC, or [as above](#let-other-computers-in) on Linux. Then, in a terminal here:

```sh
glide connect ADDRESS
```

The address is the other computer's name or IP address. Only a Mac needs nothing more: add `:7421` for a
Windows PC and `:7422` for a Linux PC. If both computers are on Tailscale, Glide uses that by itself.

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
computer can be pasted on the other; **Clipboard sync** in the menu turns that off, and
`--no-clipboard` for one connection. What a program copies on a computer while it is locked stays there.

**Files and folders:** drag them from a file manager onto the window, or copy them and choose **Files → Send
files copied here** in the menu. The other computer saves them. On a Windows PC you can also paste files you
copied here straight into any folder; clipboard sync has to be on. Hyprland and Sway don't pass on drags from
programs that run under Xwayland: copy there instead. To get files, copy them there and paste them here in any
folder of the file manager, with clipboard sync on. Or press Ctrl+Alt+Shift+V: then they land in the folder `Glide` in your Downloads folder, readable only by you, and Glide
never opens them or makes them executable. Nothing is overwritten. In `~/.config/glide/config.json`, `"file_transfer": false` turns
all of this off, `"file_receive": false` only lets you send, and `"download_dir"` names another folder.

**If Glide says HOST KEY CHANGED,** the other computer isn't the one you paired. If you reinstalled Glide
there, `glide forget ADDRESS` lets you pair again. Otherwise somebody may be pretending to be it.

## Update

```sh
cd glide
git fetch --tags
git checkout "$(git describe --tags --abbrev=0 --match 'v*' --exclude '*-*' origin/main)"
cd packaging/linux/arch
makepkg -si
```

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

- **Works:** picture, keyboard, mouse and cursor, clipboard, files, the PC's sound,
  [game controllers, touch and pen](#game-controllers-touch-and-pen) once you allow them, choosing which monitor the
  other computer sees, a screen that fits it, and showing it that the PC is locked.
- **Not yet:** the graphics card's video encoder (the processor encodes the picture, as H.264), sharp
  text mode, GNOME, KDE and X11.
- **The mouse pointer** moves without the picture's delay, except over apps that draw a pointer of their
  own (some games and design programs) and with a Hyprcursor-only theme: there it is part of the picture.
- **After a restart** nobody can connect until someone has unlocked the disk and logged in at the PC.
- **Passwords you copy** are kept from the other computer only when the password manager marks them as
  secret.

When it controls another computer:

- **Works:** picture, keyboard, mouse and cursor, game controllers, touch and pen, sound, clipboard, files, choosing the display, full screen,
  reconnecting by itself, and saying so while the other computer shows its lock screen or a prompt that can't be
  answered from here.
- **The picture** is decoded by the graphics card if it can, which hasn't been tested on a real one yet.
  Without that, the processor does it, and Glide asks for at most 1920 pixels across and 60 frames a second.
- **Not yet:** a list of your computers and a settings window, sharp text mode, the relative mouse for games,
  security keys and USB devices.
- **After you close the window,** Glide keeps running as long as what you copied on the other computer is on
  the clipboard: on Wayland it would be gone otherwise. Ctrl+C in the terminal ends it.
