# Design: game controllers, touch and pen

Status: **built, 2026-12-24.** The wire format is in [PROTOCOL.md](../PROTOCOL.md) §3.10 (touch and pen) and §11
(controllers). For people who use Glide: [USER_GUIDE.md](../USER_GUIDE.md#game-controllers-touch-and-pen).

## Goal

What is plugged into or built into the computer in front of you works on the other one as what it is. A
controller is a controller there, a finger is a finger, and a pen has pressure and tilt. Where that can't be, a
finger or pen still works as a mouse, and Glide says once why a controller does nothing.

## What the other computer sees

| Host | Controllers | Touch | Pen |
|---|---|---|---|
| Windows | Xbox 360 controller, if the ViGEmBus driver is there | `InjectSyntheticPointerInput` | the same |
| Linux | Xbox 360 controller through `uinput` | `uinput` touchscreen | `uinput` tablet |
| Mac | no | no: arrives as a mouse | mouse events with tablet data, as a tablet's driver makes them |

### Every controller looks like an Xbox 360 one

Games know that controller everywhere: XInput on Windows is made for it, and Linux games and Steam have it in their
lists. A PlayStation controller therefore works in every game, but the game shows A, B, X and Y. Buttons go by
their place, not by their letter, so a Nintendo controller's bottom button is A. Motion sensors, the touchpad's
surface, lights and adaptive triggers are not carried. The protocol sends the kind of controller, so a
host can present others later.

### Windows: ViGEmBus, but only if it's there

Windows takes a virtual controller only from a driver. Many game streaming programs install ViGEmBus. Its
makers have retired it, so there will be no fixes for it, and Glide doesn't ship, install or recommend it.
Where it is already installed, Glide uses it. Where it isn't, the viewer says so when somebody presses a button.

The alternatives: a driver of our own needs Microsoft's signature for every release and puts Glide's code into the
kernel or the driver host. Hooking games' XInput calls is what cheats do, and anti-cheat software treats it so.

Glide speaks to the driver itself, in `windows/src/host/win/pads.rs`. Each controller has a handle of its own, and
closing it unplugs the controller, also when Glide crashes.

### Linux: `uinput`

The kernel makes the devices, so every desktop and game takes them. `/dev/uinput` belongs to root, because whoever
can write to it can type and click as anybody at the computer. Glide changes nothing about that by itself. It
writes the command into its log and [LINUX_HOST.md](../LINUX_HOST.md#game-controllers-touch-and-pen) explains it.

The rule in it uses `uaccess`: the person signed in at the screen gets access, and loses it when they sign out
or somebody else takes over the screen. A program that opened the device before that keeps it open, though. So the
host asks systemd-logind before **every** write whose session is at the screen, and writes nothing if it's another
one, or if that can't be told. `sd_seat_get_active` reads a small file for that, without a message to another
process: about 12 µs, or 0.3 % of one processor core for a controller that is moved all the time (250 times a
second).

On Hyprland, touchscreen and pen are tied to the display that is shown. Other desktops offer no way for that, so
there they are offered only if the computer has a single display.

### Mac

- **Controllers:** a virtual one needs the entitlement `com.apple.developer.hid.virtual.device`, which Apple
  grants per app. Glide doesn't have it, so the host answers "not possible".
- **Touch:** macOS has no touchscreens and no such input.
- **Pen:** a tablet's driver on a Mac makes ordinary mouse events that also carry pressure and tilt, and one
  event when the pen comes near or leaves. Glide does the same, which needs only the Accessibility permission it
  has anyway. Programs that don't know pens see a mouse. A barrel button makes it a right or middle click, as with
  those drivers.

## In front of the user

| Viewer | Controllers | Touch and pen |
|---|---|---|
| Windows | XInput; PlayStation ones by their raw reports | `WM_POINTER` messages |
| Linux | `/dev/input/event*`, which the desktop opens to the person at the screen | `wl_touch`, `zwp_tablet_v2` |
| Mac | GameController | tablet data of mouse events; a Mac has no touchscreen |
| iPhone and iPad | GameController | the Apple Pencil as a pen; fingers are gestures ([IOS.md](IOS.md#touch)) |

- **When states are sent:** only while the session's window has the keyboard and nothing of Glide's own, such as a
  menu, has taken it. So you can play on your own computer beside a session. Handing the keyboard back with the
  shortcut takes the controller back, too.
- **A locked computer sends nothing.** Windows and macOS don't always tell a window that the lock screen has come,
  and controllers keep reporting. So the viewers ask before they send.
- **On Linux, controllers stop when this user isn't at the screen.** After "switch user" Glide closes them, and opens
  them again when the user is back. It asks systemd-logind for that, as the host does, and "can't tell" is a no.
- **What was already pressed** when the window gets the keyboard counts only after it was released.
- **It isn't on the window's thread.** A slow window doesn't delay a controller. A window that hangs for 2 seconds
  counts as one without the keyboard, so nothing keeps running unattended.
- **Glide's own virtual controllers** are skipped, so two computers that control each other don't lend one back
  and forth.

**Touch as a mouse**, for hosts without touch: a tap clicks, holding still is a right click, a moving
finger drags, two fingers scroll.

## Nothing stays pressed

The same three rules hold for fingers, the pen, controllers and rumble:

1. What is held is confirmed every 500 ms.
2. Whoever hears nothing for 2 seconds lets go of it: the host of a button, the viewer of a motor.
3. The end of a session or another display lets go at once. So does a locked screen on a PC and on GNOME, where
   the viewer can't use it. On Hyprland and KDE the lock screen takes the viewer's input, so controllers go on there.

## Tested

- The vectors and the rules above, in Python, Rust and Swift.
- Linux: a virtual controller, touchscreen and pen, made by Glide and read back from a real kernel.
- Windows: two fingers and a pen with pressure, tilt, barrel button and eraser, injected by Glide and received by a
  real window.
- Not yet: a controller in somebody's hands, ViGEmBus, a real touchscreen or pen, a game.
