# Controlling a Linux PC

**Preview.** Glide lets your other computers control a Linux PC that runs
[Omarchy](https://omarchy.org) (4.6 or later), or Hyprland on an up-to-date Arch Linux. It has run
only in a virtual machine so far, with Glide's test viewer: not yet with the Mac or Windows app, and
not on a real graphics card. Using Linux to control *another* computer isn't possible yet.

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

Glide is off after installing: nothing listens. Run these in a terminal on the PC, as yourself and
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

Settings, keys and pairings are in `~/.config/glide`, readable only by you. The log is
`journalctl --user -u glide-host`; [what it contains and how to delete it](PRIVACY.md#linux-preview).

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

- **Works:** picture, keyboard, mouse and cursor, clipboard, the PC's sound, choosing which monitor the
  other computer sees, and showing it that the PC is locked.
- **Not yet:** the graphics card's video encoder (the processor encodes the picture, as H.264), sharp
  text mode, file transfer, UDP video, GNOME, KDE and X11.
- **The mouse pointer** moves without the picture's delay, except over apps that draw a pointer of their
  own (some games and design programs) and with a Hyprcursor-only theme: there it is part of the picture.
- **After a restart** nobody can connect until someone has unlocked the disk and logged in at the PC.
- **Passwords you copy** are kept from the other computer only when the password manager marks them as
  secret.
