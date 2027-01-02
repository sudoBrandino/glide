# Plan: the Linux viewer

Status: approved, 2026-12-23, for a version after 0.9.6. Built so far: window, picture, keyboard and
pointer, sound, clipboard, session bar and menu (`linux/viewer/`, [what works](#built-so-far)). ✔ = checked on Omarchy 4.6.2 or in the source
of its Hyprland (0.57.2); ◻ = still to be measured. Background: [LINUX.md](LINUX.md).

**The first version:** `glide connect ADDRESS` opens a window. You pair, see the Mac, type, use the
mouse, and disconnect.

## What it shares with the Windows viewer

- **As it is:** network, encryption, pairing rules and pins (`net.rs`, `peers.rs`), UDP video, settings,
  shortcuts (`hotkeys.rs`), key routing (`input.rs`), the video queue, sound buffering, displays,
  latency numbers and the log. All of it already builds and is tested on Linux.
- **The session** (`viewer/session.rs`, #235): connecting, retrying, pairing and handling the host's
  messages. The window, the sound and what runs beside the session are behind three traits (`Platform`,
  `Sound`, `Extras`), which `linux/viewer/mod.rs` implements for Linux.
- **New for Linux:** window, input events, putting the picture on the screen, sound output, and the
  viewer's end of the clipboard.

## Window and drawing

- **One window per session, one process per window**, as on Windows. It uses `wayland-client`, which
  the host already uses, and no windowing library: Glide's own windows need only pixels and events.
- **The computer list, Settings, questions and menus** are Glide 1's `ui/` unchanged. `ui::surface` takes
  events and returns the pixels that `wl_shm` expects. A Linux `ui_window` does what the Windows one does.
- **The session bar, notes and status** are Glide 1's `ui/session.rs`. Each is a finished see-through
  picture, so it becomes a small surface of its own above the video, and the desktop blends it. Moving
  the bar then costs no video frame, and the code that shows the video knows nothing about it.
- **The video** has its own surface too. Software pictures go there through shared memory, scaled by the
  desktop (`wp_viewporter` ✔). Pictures from the graphics card are drawn there with Vulkan, which hybrid
  mode's canvas needs anyway. Swapping one for the other changes nothing else.
- One video pixel is one screen pixel at 150% (`wp_fractional_scale` ✔).

## Decoding

FFmpeg, in this order: Vulkan Video, then NVDEC (NVIDIA) or VA-API (AMD, Intel), then the processor.
The choice is made at run time: a card is used only if it decodes a short built-in clip exactly like the
processor. When it fails twice within ten seconds during a session, the next way takes over in the same
connection: it asks for a keyframe and, on the processor, for a smaller picture. `GLIDE_TEST_CARD=100`
(builds with `test-hooks`) plays a card that breaks after 100 pictures ✔.

Time per picture on this server's processor under load, converted for the screen (60 fps leaves 16.7 ms):

| | H.264 | HEVC |
|---|---|---|
| 1920×1080 | 6 ms | 11 ms |
| 3840×2160 | 19 ms | 46 ms |

So without a graphics card the viewer asks for H.264, at most 1920 wide. **4K needs the card**, and
that part can't be tested here: the server has none. ◻

## Keyboard and mouse

- Keys are sent by position, so the Mac's layout applies, with the same Ctrl/Command switch as on Windows.
  On PCs and Linux computers Ctrl stays Ctrl. The host says what it is (`HostType`, §3.8); one that
  doesn't is taken for a Mac, as in the Windows viewer.
- Caps Lock with another job (Escape, Control) sends that job. Omarchy's Compose on Shift+Caps Lock goes
  only to Linux computers: a Mac or PC would switch capitals.
- Glide asks for `keyboard-shortcuts-inhibit` while its window has the keyboard. Hyprland then holds back
  its own shortcuts ✔, so Super+1 or Super+W reaches the Mac. Two exceptions: shortcuts marked
  `dont_inhibit` (none in Omarchy's settings ✔), and a user who turned this off in Hyprland.
- While Glide holds the shortcuts, the desktop's own volume and brightness keys don't work either. So
  Glide turns the volume itself (`wpctl`), here, where the sound plays. Brightness keys do nothing.
- Ctrl+Alt+Shift+K always gives the keyboard back. Losing the focus releases every held key on the Mac.
- Wayland doesn't repeat held keys for a program, so Glide does, at the desktop's own rate.
- The pointer takes the Mac cursor's shape and is drawn by the desktop, so it has no video delay.
  Capturing the mouse for games comes later (`pointer-constraints` and `relative-pointer` ✔).

## Clipboard and sound

- **Clipboard:** the host's Linux code (`ext-data-control` or `wlr-data-control`), with its rules for passwords, connected to
  the viewer's side. It works without the focus. On Wayland copied content goes with the program that
  put it there, so after a session Glide keeps running without a window until something else is copied.
- **Sound:** PipeWire plays from the same buffer the Windows viewer uses, 512 samples (11 ms) at a time.
  With 256, pieces were lost on a busy computer without real-time priority. How much waits follows the network
  (PROTOCOL.md §3.2).

## Order

1. **Move the session** out of `win/app.rs`.
2. **First version:** window, software picture, keyboard, mouse and cursor, the pairing question and the
   status card from `ui/`, `glide connect`. Tested in the virtual machine against `mock_host.py` and
   Glide's own Linux host, then once against a real Mac.
3. **Sound and clipboard, UDP check, session bar and menu.**
4. **Hardware decoding.** Needs a computer with a graphics card. It decides whether 4K is usable.
5. **The app:** computer list, Settings, this computer, an entry in the launcher.
6. **Then** files, sharp and hybrid mode, mouse capture.

## Built so far

`glide connect ADDRESS`. Checked on Omarchy 4.6.2 in the virtual machine
and on Sway without a screen, against `mock_host.py` and Glide's own Linux host:

- The picture is exact to the pixel at 150%, and arrives in the window's size again after resizing and
  full screen.
- Super+W, Super+Return, Alt+Tab and Print reach the other computer; after Ctrl+Alt+Shift+K they are
  Omarchy's again. Held keys repeat, and lock keys, buttons and the wheel arrive.
- One pointer, in the other computer's shape or, where that isn't known, the one in its picture.
- H.264 at 2560×1440 on this server's processor: 3.6 ms to decode, 1.1 ms to draw (median).
- Sound: the right pitch and level on a dummy output, and 34 to 69 ms from capture to PipeWire's output
  on one computer. The volume keys and muting work.
- The session is the one the Windows viewer uses: a lost connection comes back by itself, with the last
  picture dimmed and a message over it. That and the notes after a shortcut are sharp at 150% (seen on Sway).
- The pairing question is in the window, in Glide's look. Keys and clicks go to it while it is open, and
  Omarchy has its shortcuts back meanwhile. As on Windows, Cancel has the keyboard and a yes counts only
  after a second in front.
- The session bar at the top edge and the menu below it, from `ui/` and `menu_model.rs`, without what this
  viewer can't do yet. Disconnect and connect again, full screen, the display, clipboard sync, the
  shortcuts to send and pinning the bar work with the mouse; the menu opens with Ctrl+Alt+Shift+Space
  too and is used with the arrow keys. While it is open, no key or click reaches the other computer, and
  it follows when the connection is lost or comes back.
- The stats overlay (Ctrl+Alt+Shift+H, or in the menu) with the Windows viewer's numbers, and the turning
  circle while it connects.
- In a tile as narrow as 380 points, at 160%: the bar shortens the name and keeps its buttons, the menu
  is as wide as the window, and a message is taller instead of being cut off.
- When the other computer's key has changed, the message says so, and `glide forget ADDRESS` lets the two
  pair again.
- The picture over UDP, against `mock_host.py` on Sway: with 2% of the packets lost and 5% out of order it
  showed 59 of 60 pictures a second. Blocked or cut off, it goes on over TCP by itself.
- Clipboard both ways: text and a 5.8 MB picture. What a password manager marks as secret isn't sent.

All of this was seen on Omarchy, sound included (a pure tone without a gap); only the viewer's clipboard and UDP
ran on Sway alone at first. On 2026-12-24 it also ran from Omarchy against a real Mac, over TCP: pairing, picture,
keyboard, clipboard both ways, a file each way, sound and reconnecting. Not yet: a Windows PC, UDP with a Mac, a graphics card, a
touchpad, two monitors.

## Open

- **When this computer can't keep up** (three seconds in a row with more than 90% of the time spent on
  pictures), the viewer asks for fewer pictures (120, 60, 45, 30 a second), and only then for smaller ones
  (1920, 1600, 1280 wide): text stays sharp, and a Mac doesn't rearrange its desktop. It goes straight to
  what the measured time per picture allows. After ten seconds of movement with enough room it tries one
  step more, and waits twice as long each time that was too much (`linux/viewer/pace.rs`).
  Measured against Glide's own Linux host, with the viewer on one core that ten other programs shared for
  12 seconds: after 3 seconds it asked for 1280×720 at 30, and went back up when they had ended.
- **Files** are sent by dropping them on the window or, instead of a file dialog, from the clipboard: a dialog
  would need D-Bus and a portal, and every file manager can copy. Files copied on the other computer come with
  Ctrl+Alt+Shift+V. They aren't put on this clipboard (PROTOCOL.md §6.7): on Wayland a pasted list names files
  that exist already, so all of them would have to be fetched whenever any program looks at the clipboard.
- **Clipboard sync** follows its switch in the menu, and the setting: the viewer looks at the config file
  once a second. A session that started with it off connects again to turn it on, if the switch was used.
  Turning it off counts at once, even if the setting can't be saved.
- **The port.** A PC's address needs `:7421` and a Linux computer's `:7422`, as in the other viewers.

## Risks

- **No graphics card to test on.** Steps 1 to 3 don't need one; step 4 does.
- **NVIDIA with Vulkan on Wayland** has an open report of a memory leak ([LINUX.md](LINUX.md), GPU test
  list, point 8). The shared-memory path stays as a fallback.
- **GNOME and KDE:** the window works there too, but GNOME asks the user before it hands over shortcuts,
  and it has no `ext-data-control`, so the clipboard needs another way. ◻
