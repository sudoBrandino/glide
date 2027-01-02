# Design: Glide on GNOME and KDE

Status: **in progress**, 2026-12-24. Background: [LINUX.md](LINUX.md) and [LINUX_VIEWER.md](LINUX_VIEWER.md).
✔ = seen on a running desktop (GNOME Shell 50 and KWin 6.6 of Ubuntu 26.04, in a virtual machine) or read in its
shipped code. No real graphics card was tested. ◻ = still to be checked.

Hyprland keeps the code it has. GNOME and KDE get their own way to capture and to type, behind the same
three interfaces: a picture source, input devices, a cursor.

## Which way on which desktop

| Desktop | Picture and cursor | Mouse and keyboard | Clipboard | Asks somebody? |
|---|---|---|---|---|
| Hyprland | `ext-image-copy-capture` | virtual keyboard and pointer | `ext-data-control` | no |
| GNOME 47 and later | `org.gnome.Mutter.ScreenCast` over PipeWire | `org.gnome.Mutter.RemoteDesktop` | the same | no |
| KDE Plasma (including 5.27 and 6.3) | `zkde_screencast` over PipeWire ✔ | `org_kde_kwin_fake_input` ✔ | `ext-data-control` ✔ or `zwlr_data_control_manager_v1` | no |
| Others with the portal | ScreenCast portal over PipeWire | RemoteDesktop portal | none | once |
| Everything else, X11 included | – | – | – | says that it can't |

**Why not the portals first?** They are the official door for programs, and on GNOME and KDE they show a
question that somebody at the computer has to answer. A *restore token* avoids the question the next time, but
it works only once: each start hands out the next one. If Glide or the computer stops in between, or a monitor
was changed, the question is back, and nobody is there to answer it. For a computer that you reach from far
away that is the wrong way to fail.

**What Glide uses instead** is what the desktops' own remote desktop programs use (GNOME Remote Desktop, KRdp).
Consent stays where it is on Hyprland: the host is off until its user runs `glide host on`, and each computer is
paired with a code that is compared at both.

- **GNOME** offers it on the session bus to every program of the user that isn't in a sandbox. While it is
  used, GNOME shows an orange button in the top bar that ends it ([below](#stopped-at-the-computer)).
- **KDE** gives it only to programs whose launcher entry asks for it by name (`X-KDE-Wayland-Interfaces`) ✔.
  So it needs Glide's package, with `dev.brandino.glide.desktop`. The entry has to name the program's whole path: with
  `Exec=glide` KDE refused, also the host that systemd starts ✔. A Glide that was only built and copied
  somewhere gets the portal. That is no protection from the user's own programs: each of them can install such an entry
  for itself. KDE shows no sign while somebody is connected.

Both are the desktops' own interfaces and can change with a new version. Then the portal takes over, with its
question, and the log says why.

## Fingers, pens and controllers

- **Fingers** go through the same interface as the mouse on both desktops, which knows the display they are on. So
  they need no permission, unlike the kernel's touch screen that Hyprland gets (`host/uinput.rs`).
- **Pens:** neither desktop's interface has them, so they use the kernel's device, once the user allowed it. KWin can
  be told which display it belongs to (`outputName` of the device on its D-Bus). GNOME can't, so with several
  displays the pen isn't offered there, and the viewer sends a mouse.
- **Controllers** are the kernel's on both.
- **With the portal** there is none of that: its question is about mouse and keyboard, so fingers and pens come as a
  mouse, and there are no controllers.

## The portal's question

Until somebody at the computer has answered, and as soon as the portal ends what they allowed, nothing goes in or out of
the session. One gate decides that for every message (`host/gate.rs`): what the viewer sends passes it before anything
is done with it, what goes to the viewer passes it before it is encrypted. A short list gets through a closed one: what
the connection itself needs, and what only ends or declines something. A message that isn't on the list waits, so a new
feature is covered without doing anything for it. What was copied before the answer isn't sent later by
itself. Whoever
allows only the picture gets what a view-only session is.

These desktops needn't say when they are locked. Glide asks the screen saver of GNOME and KDE and systemd. Without an
answer the computer counts as locked for its sound, clipboard and files.

## Stopped at the computer

GNOME's button ends all screen sharing. Viewers connect again by themselves, so ending the session isn't enough: Glide
then refuses everybody, with the answer of a paused host, which every viewer can show. A file in the user's runtime
folder says so, `stopped` (`linux/stopped.rs`), so a restart of the host doesn't change it. It ends with
**Allow again** in the notification, with `glide host on`, or when somebody signs in again.

GNOME doesn't tell a program *why* its session ended. A lock, a dark screen and a changed display end it as well. So Glide
keeps a second session without a picture for as long as the viewer's, which a changed display leaves alone. If that one
ends although GNOME would start a new one, and neither the lock nor the screen saver was on, somebody pressed the button.

KDE has no such button for the way Glide uses there. KWin (read in 6.6) ends a stream only when Glide closes it, when its
display is gone, or when PipeWire fails. So an end there is never somebody's wish, and Glide tries again.

## Choosing at run time

Once per session, by what the desktop offers and not by its name: the capture protocol → KDE's → GNOME's → the
portal. `XDG_CURRENT_DESKTOP` is only used for the words. If none works, the host says so in one sentence, in
its log and in `glide host`, with what to do: "GNOME on X11 can't be shown. Choose “GNOME” instead of “GNOME on
Xorg” when you sign in."

## The stream

- **Pictures:** PipeWire, shared memory, 4 bytes a pixel. The same encoder as on Hyprland. Pictures that stay
  on the graphics card (dmabuf) come with the graphics card's encoder.
- **The first picture on GNOME:** a stream that tells about the cursor begins without a picture, and on a still screen
  none came until something changed ✔. After 150 ms Glide takes the first one from a second stream of the same
  session, without a cursor, and ends that stream. Both end together when GNOME locks or somebody stops the sharing.
- **A turned or resized display:** the capture starts again. GNOME's old stream would stand still without an end ✔.
- **Cursor:** both desktops send its position and its picture beside the video, so the viewer draws it, without
  the picture's delay, from the first moment. None of the search that Hyprland needs.
- **Displays:** names, sizes and scales come over Wayland as on Hyprland. The main display is the one the
  desktop says is.
- **Every display at once** ([ALL_DISPLAYS.md](ALL_DISPLAYS.md)): one PipeWire stream for each. On GNOME they all
  belong to the one session that also has the mouse and keyboard, because a pointer position there is one on a
  stream. The first display starts the session, and the end of the last one ends it ✔. On KDE each stream stands
  for itself ✔. The cursor's position comes beside the main picture and is drawn into the others, as on Hyprland.
  With the portal there is one display, the one that somebody chose at the computer.
- **Sound:** as it is. Ubuntu and Fedora use PipeWire too.

## Locked, asleep, restarted

| | Hyprland | KDE | GNOME |
|---|---|---|---|
| Locked | shown, can be unlocked | shown, can be unlocked ✔ | **not shown**: GNOME ends every session when it locks and starts none until it is unlocked ✔ |
| Nobody signed in after a restart | not reachable | not reachable | not reachable |
| Screen dark, not locked | wakes up | wakes up with the first input ✔ | wakes up when somebody connects ✔ |
| Automatic sign-in turned on | reachable | reachable ✔ | reachable ✔ |

- On GNOME the viewer is told that the computer is locked and that this can't be done from here, and the picture
  comes back by itself after somebody unlocked it.
- While somebody is connected, Glide keeps GNOME from locking by itself: that would end the session in the
  middle. Afterwards the desktop's own time starts again ✔. "Afterwards" is when the session ends, when the host
  dies, because GNOME drops the request with its D-Bus connection. A viewer from which nothing has come for 15 seconds
  loses its session. A lock by hand always works ✔.
- GNOME has no say in the sound, so Glide sends none while it is locked.
- For a GNOME computer that has to be reached at any time, its owner turns off the automatic lock. The guide
  says so, and what that means for somebody who stands in front of it.
- A sign-in screen belongs to the system, not to the user. Showing it needs a service with more rights. That is
  not part of this.

### Later: reachable without anybody signed in

What the desktops have for it, looked at for a package of its own. None of it is used yet.

- **GNOME (GDM 50)** can start a session for a user who hasn't signed in, without a monitor: root calls
  `CreateUserDisplay(user)` of `org.gnome.DisplayManager.RemoteDisplayFactory`, and `DestroyUserDisplay` ends it ✔.
  A full GNOME runs then, with the user's systemd services, so a host turned on by its user starts too. Two things
  are missing in Glide ✔: that session has no display until a program asks for a virtual one (`RecordVirtual` of
  the ScreenCast interface), and Glide takes it for somebody else's, since it isn't the one on the screen.
  GDM's own service for this, `gnome-headless-session@USER`, failed on Ubuntu 26.04 ✔.
- What it means for safety has to be decided first: the user's session runs, unlocked, after every start. Nothing
  shows it at the computer, but whoever is paired can use it.
- `CreateRemoteDisplay` of the same interface is what GNOME Remote Desktop uses for its “Remote Login”: a sign-in
  screen for the other computer. It needs a service with rights of its own, and hands the connection over to the
  user's session after signing in ◻.
- **KDE:** its own server, KRdp, shares the session of somebody who is signed in ◻. Nothing to start one was found.

## The viewer

It runs on both desktops with few additions:

- **GNOME draws no title bar** for programs ✔. Glide draws its own there: name, minimize, maximize, close,
  moving and resizing at the edges.
- **GNOME has no `ext-data-control`** ✔. There the clipboard goes through the window, which works while it has
  the keyboard. What was copied on the other computer meanwhile arrives when the window is active again.
- **Shortcuts:** KDE hands them over at once. GNOME asks the user the first time and remembers the answer.

## Not in this version

X11 sessions (GNOME 50 has none any more, and KDE is ending its own), the desktops' virtual monitors for a
computer without a screen, and Plasma or GNOME sessions that are started only for a remote user.
