# A screen that fits the viewer, on a PC or Linux computer

Status: 2026-12-24, built for Windows and Hyprland, not tried on a real PC yet. Glide for Mac makes a screen that fits the viewer (`docs/VIRTUAL_DISPLAY.md`).
A controlled PC or Linux computer always shows its monitor as it is: a 4K picture squeezed into a laptop
is soft, an ultrawide one gets bars, and text made for a monitor on the desk is tiny on a Retina screen.

## What the user notices

- Nothing to set. When a viewer connects and another mode or text size clearly fits its screen better,
  the computer switches. When the viewer leaves, everything is as before.
- The viewer's menu has **Display mode**: automatic, fits with text at 100, 150 or 200 %, or don't change it.
  These are the five choices a Mac has, under names that mean something on a PC. The menu is there when the
  host says so (`DisplayInfo`, PROTOCOL.md §3.3).
- The owner of the PC can turn it off: `"display": {"mode": "manual"}` in `host.json`, the Mac's key.

## When it switches

Automatic decides once, when the viewer connects or picks another display. A mode is worth what the viewer
sees of it: how much of its screen is filled, and with how many pixels, less if they have to be scaled.
Another mode has to be better by a quarter. Examples, monitor → viewer:

| Monitor | Viewer's screen | Automatic |
|---|---|---|
| 3840×2160 | 1920×1080 | 1920×1080, pixel for pixel |
| 3440×1440 | 1920×1080 | 1920×1080, no bars |
| 3840×2160 or 2560×1440 | MacBook, 3024×1964 | the mode stays: every other one shows less |

The scale (text size) follows the viewer's too, but only if text would come out smaller than two thirds or
larger than one and a half times of what it is there.

It never switches:

- for a view-only session, or while the lock screen or an administrator prompt is up (it waits for the desktop);
- on Automatic, while somebody uses the PC: a key or the mouse moved in the last minute, and not through Glide;
- while a full-screen game or a presentation runs. This also holds back the menu's choices and the way back:
  the PC gets its mode back when the game ends;
- because a viewer's window is resized. The size of the viewer's *screen* counts, not of its window. A
  tablet that is turned counts when it has been still for 3 seconds, and only where a switch doesn't flash
  (Hyprland);
- for a monitor that showed no picture within 6 seconds after an earlier switch: it gets its mode back at
  once, and Automatic leaves it alone from then on. Choosing a mode in the menu tries again;
- below 1280×720, or to an interlaced mode.

With all displays shown at once (PROTOCOL.md §13) none is fitted. The display gets its own mode back before the
second one is shown, and the viewer's menu can't choose one meanwhile. When only one is shown again, what was
chosen before counts again. A game in full screen keeps its mode in this case too, and the others are shown
next to it.

A session waits up to a quarter of a second for the viewer to say what its screen is like before it shows
the first picture. So the picture doesn't change its size right after it appeared.

## Putting it back

One keeper per host process owns this, not the session, so a session that dies takes nothing with it. The
session asks it on a thread of its own: a desktop that takes seconds to answer holds up neither the picture nor
input nor leaving.
Before the first switch it writes down what there was (`display-restore.json`, next to `host.json`):
arrangement and modes of all monitors with refresh rates, HDR, scale, and where the windows were.

| What happens | What the keeper does |
|---|---|
| The viewer leaves or the connection drops | waits 10 s for it to come back, then restores |
| Glide quits | restores first |
| Glide crashes | it is started again, finds the file and restores |
| Restart or sign-out of the PC | Windows itself forgets the mode (it is never saved to the registry); Glide puts back the scale, which Windows does save |
| A monitor is plugged in or unplugged | the old arrangement doesn't fit any more: only the switched monitor gets its own mode back, if it is there. If it comes back later, then |
| Somebody changes the mode by hand | theirs stays, and Glide doesn't switch again in this session |
| The viewer shows all displays | restores at once, and fits again when one is left |
| Another viewer connects or picks another display | restores the first display, then decides again; what is written down stays the very first state |
| Restoring fails (a prompt or a game is up) | tries again every 3 seconds |
| Somebody sits down at the computer during a session | Windows: nothing, the picture is the same on both. Hyprland: after about a second of use the monitor gets its workspaces back, and Automatic leaves it alone for the rest of the session |

Windows that the switch moved go back to their place. Windows the user moved during the session stay.
What the keeper does is checked in tests with a stand-in for the display functions.

## Windows

`EnumDisplaySettingsEx` lists the modes; `ChangeDisplaySettingsEx` tests, then switches, without saving.
`QueryDisplayConfig`/`SetDisplayConfig` write down and restore the arrangement. The scale of one monitor can
only be set through two undocumented requests of `DisplayConfigSetDeviceInfo` (-3 and -4), as Windows'
own Settings do; if they fail, only the mode is fitted. Which scales there are depends on the mode, so after
the switch the closest one is taken. The refresh rate is kept if the new mode has it,
else the closest one is taken.

## Hyprland

Hyprland can make an output without a monitor, of any size, scale and refresh rate. So the monitor on the
desk is never switched: Glide makes the output `GLIDE`, moves the workspaces of the streamed monitor onto it
and moves them back at the end. In the viewer's display list it takes the place of that monitor, with the
same name and id. If Glide crashes, the next start removes the output; Hyprland itself moves the workspaces
back. A computer without any monitor gets the output in the same way when a viewer connects.

- It needs Hyprland 0.55 or newer with the Lua configuration (Omarchy 4 has it): `eval hl.monitor({…})` sets
  the output's size. Others have no way that is the same everywhere, so nothing happens there.
- The output has at most as many pixels as 4K, in the viewer's shape.
- Meanwhile the monitor shows an empty workspace called *Glide*. It has a name and no number, so that the
  viewer's shortcuts don't lead there. After the session the monitor shows the workspace the viewer used last.
- Omarchy gives each monitor ten workspaces of its own: Super+3 is the third of the monitor in use, number 13
  on the second one. So the workspaces also get the output's numbers while they are there: the bar still says
  3, and Super+3 leads to the same windows. Which numbers those are is in
  `~/.local/state/omarchy/monitors/workspaces`, which Omarchy's bar reads too. Glide only reads it.
- A workspace that a rule ties to the monitor is brought along when it shows up there.
- Special workspaces (the scratchpad) stay where they are.
- Hyprland remembers which workspaces an output had when it went away, and brings them to the next one of the
  same name, even from another monitor. Glide puts that right before it moves
  anything.
- When Hyprland reads its configuration again, for example with a new theme, it forgets what `eval` told it.
  The keeper sees that and says it again.
- Nothing flashes here, so a full-screen program on the monitor doesn't delay the way back.

Whether somebody is there comes from the desktop's idle notifications (`ext-idle-notify-v1`). Hyprland takes Glide's own
changes for input too, so what follows one of them within 3 seconds doesn't count, as after the viewer's input.

GNOME and KDE: the same keeper, with a new stand-in screen made by their own functions (`RecordVirtual` of
Mutter, the virtual output of KWin). That belongs to the GNOME and KDE work.

## On the wire

- `SetDisplayPreference` and `DisplayInfo` (§3.3) as they are; PC and Linux hosts now use them too.
- `ViewSize` (§3) gets three optional fields at its end: `u16 screen_w`, `u16 screen_h`, `u16 scale`
  (percent): the whole screen the viewer's window is on. All three or none: 5 to 9 bytes are malformed. Older
  hosts ignore bytes after the fields they know. A viewer sends it once right after `HostType` names a PC or Linux computer, and when it changes. Without
  it (an older viewer) Automatic leaves everything as it is.

## A PC without a monitor: the driver

Windows shows a desktop only on something that looks like a monitor. Without one, or for a size no monitor
mode has, it takes an *indirect display driver*. What there is (December 2026):

| Driver | Licence | Signed by | Verdict |
|---|---|---|---|
| [Virtual Display Driver](https://github.com/VirtualDrivers/Virtual-Display-Driver) 26.12.3 | MIT | SignPath Foundation, an ordinary certificate | The best one, but not to be shipped: administrator rights; every program may open its control pipe; open reports of the real monitor staying black after a crash and after a Windows update; its own guide says to remove it before large graphics driver updates |
| SudoVDA (Apollo) | MIT / CC0 | itself; the installer adds that certificate to the trusted roots | no |
| RustDesk's driver | MS-PL | a test certificate, installed the same way | no |
| Parsec's | proprietary | Parsec | no permission found to pass it on |
| [libvirtualdisplay](https://github.com/LizardByte/libvirtualdisplay) (Sunshine) | MIT | planned: their own certificate | not released yet; by its design the one to wait for |

**Recommendation: ship none and depend on none now.** So the part of Glide that would talk to a driver isn't built.
What works today without any: an HDMI or DisplayPort dummy plug (about 10 USD). Windows takes it for a monitor
with many modes, and Glide fits it like any other. The same goes for a virtual display somebody installed
themselves. Look again when libvirtualdisplay has a signed release.

What a driver of our own would take:

- **Code:** Microsoft's `IndirectDisplay` sample (MS-PL) is the base of nearly all of these. The driver itself is
  small. The work is in everything around it: installing, updating, removing, sleep, driver updates, several
  graphics cards, HDR, and never leaving a black screen behind.
- **Signing**, one of:
  - Microsoft's attestation signing: an EV certificate (about 250 to 700 USD a year from resellers in December 2026, for a registered company) and a
    Hardware Dev Center account. According to news reports of 18 December 2026, Microsoft will accept only
    fully tested drivers (WHCP, with the HLK test suite) from the second half of 2027.
  - An ordinary certificate, which Windows accepts for this kind of driver (it runs outside the kernel), with a
    prompt whether to trust the publisher. Azure Artifact Signing costs about 10 USD a month; whether it may sign driver catalogs isn't
    confirmed. Glide has no SignPath project (`docs/RELEASING.md`).
- **Risk:** a broken display driver leaves the user without a picture on a computer they may only reach
  remotely. Installing needs an administrator, the Microsoft Store version of Glide can't bring a driver, and
  every new Windows version needs a test on real PCs.

## Decided against

- **`CDS_FULLSCREEN`** for the switch: Windows then doesn't lay out the windows for the new size.
- **Switching the monitor's mode on Hyprland:** the output without a monitor fits exactly and leaves the monitor alone.
- **Following the window's size:** on a real monitor each step is a black flash.
- **Asking the viewer first:** whoever wants none of it picks *Don't change*.
