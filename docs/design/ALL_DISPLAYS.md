# Every display at once

Status: built; not yet used with real computers and several monitors. The wire format is [PROTOCOL.md](../PROTOCOL.md) §13.

**For the user.** *Show all displays* in the menu (only with two or more). Each display of the other
computer opens in its own window; in full screen, each goes to a monitor of its own. The pointer moves from
one to the next. Closing a window stops only that display. With one display, nothing is different anywhere.

## Decisions

**An extra display is a complete second video stream, wrapped in an envelope.** `StreamData` carries the
messages that exist already, so every codec, check and test vector still holds, and the main stream doesn't
change by a byte. The other way, a stream number in every video message, would have changed each of them.

**Every stream has a UDP path of its own.** One shared path would need its own order, epochs, loss reports
and resync points for each display inside it: a second version of §9 in three languages. A path per stream
gives all that for nothing: a lost datagram on one display never delays another, and a path that fails takes
only its own display back to TCP. What it costs is a socket (none on the Mac, which has one for all) and a
few keepalives per second. The paths share one line, though, and each has its own rate control; see
*priority*. Through a meeting point only the main display has one: the tunnel hands UDP datagrams to one
socket at each end. The other displays go through the tunnel's TCP, which has its own congestion control.

**The main stream stays special.** It carries what belongs to the session, and a viewer or host without this
feature knows nothing else. So its window can be closed only by pausing it (`StreamClose(0)`).

**A display is in one stream at most.** Windows refuses a second capture of the same display in one program,
and nobody needs it.

**The host decides what to give up, and measures it.** Encoders limit sessions (NVIDIA's consumer cards) and
pixels per second, and neither can be asked reliably. So there is only a generous ceiling (§13, *Limits*).
Below it, every stream starts at full rate, and when the display in use comes up short, the others step down
(§13, *When it gets tight*). The display in use never gets a fixed limit, so that it is as fast as alone, on a
weak processor too. The ceiling only decides what the others start with, down to 15 pictures a second, and
whether there is room for one more. For the processor it comes from a measurement (`the_speed_of_one_core` in
`linux/encode.rs`): x264 as Glide uses it encodes 35 to 51 million pixels per second and thread on a server
processor of 2014 with all its threads busy. So two threads are enough for two displays of 1080p, four for two
of 1440p, and eight for two of 4K. A Mac without an encoder in the graphics card (a virtual one) uses
the same number; it hasn't been measured there.
Its shortage shows in three places: pictures that wait for the network, an encoder that takes longer than a
frame lasts, a UDP rate well below its ceiling. A stream whose encoder can't start is refused with reason 4
and the viewer says so in that window; the others go on. If the last encoder is a processor one, the same
rule slows it down.

**Latest picture wins, per display.** Each stream has its own capture, encoder and queue of at most two
frames, on the viewer too. A slow window never holds up another one.

**Sharp mode** (§3.1) works per stream, because the base layer, sharp layer and canvas all belong to a
`VideoConfig`. The sharp layer comes when a display has been still for 200 ms, so it rarely meets motion on
the same display; on others, it counts as encoder time like everything else.

**On the viewer** each window has its own decoder and draws only when its display changed. A still display
costs nothing. On Linux a decoder that fails makes way for the next kind in its own window. On Windows, what
fails on the graphics card is given up for the session, as with one display, but not while it works in another
window: then the card has no room for one more, and only the new window says so.

On a Mac each window also counts its own pictures that wait for the decoder (`VideoBacklog`). With one display a full
count holds the connection back, which tells the host to send less. With several that would stop the other displays
as well, so there the window that is behind leaves pictures out until its next keyframe instead. Sharp mode is one
setting for the session. If the sharp layer fails in an extra window, only that window goes on without it.

Where the processor decodes, each picture is at most 1920 pixels wide and each window has a pace of its own
(`pace.rs`): one that can't keep up asks for smaller pictures for itself. The rate holds for the whole session,
so the slowest window decides it. When a window opens and there are too few cores for all of them, they start
with 45 or 30 pictures a second instead of falling behind first.

**The pointer** goes to the window under it, so that moving between windows just works. During a drag, the
window where it began keeps getting the pointer. Windows and macOS say which window is under it. Wayland
doesn't, so the viewer there computes it from the other computer's own arrangement (*crossing rule*). So do
the others where no window of the session is under the pointer.

**Touch and pen** go to the display of the window they are on, wrapped like a pointer move. Fingers have one
set of numbers and there is one pen for the whole session, so two hands on two monitors work, and a finger that
slides off a window stays with it. Windows has one touchscreen for the whole desktop and wants all of its fingers
in every frame, so there each finger brings its display along. Hyprland ties a touchscreen to one display, so
there each display gets one of its own.

**A game controller** belongs to the session and not to a window. It is read while any of the session's windows
has the keyboard, and once, however many there are.

**A fitted screen** ([FITTED_SCREEN.md](FITTED_SCREEN.md)) and all displays: one or the other. A monitor in
another mode moves its neighbours, and the arrangement is the point here. So a PC or Linux computer gives its
display the own mode back before it shows a second one, and may fit it again when only one is shown. What is
refused is refused before anything happens to the monitor, and after a display that failed it keeps its own mode
for a while, since the viewer asks again: a monitor that switches back and forth is worse than one that doesn't
fit. The viewer's menu says so. A Mac leaves the modes of its monitors alone anyway, and its virtual display takes the place of the
main one.

**Full screen** is for all windows together: they take the viewer's monitors in the arrangement that comes
closest (*arranging rule*). Displays without a monitor keep a window. Leaving full screen in one leaves it
in all.

**What is remembered:** *Show all displays*, for each computer. A window that was closed stays closed until
the end of the session, and across a reconnect; choosing the display in the menu opens it again.

**Choosing a display** while all are shown (menu, shortcuts) brings its window to the front. It doesn't
switch anything.

**The clipboard on a viewer with GNOME** belongs to the window that has the keyboard, and each window has its own
connection to the desktop. So Glide listens on all of them, and what is copied goes over once.

## Security

`StreamData` hides one message in another. So there is a short list of what may be inside, and the decoder
drops everything else before anyone sees it: keys, clicks, clipboard, files, pairing, power, secure screens
and whatever comes later. Pointer moves, touch and pen are the only input on the list, and the permission check
and the block while the PC shows a prompt or its lock screen apply to them. Every type is tested in both directions,
and the fuzz tests cover the envelope.

A viewer can ask for many captures at once. The host has limits for their number, their pixels per second
and what waits for each (§13, *Limits*), and refuses the rest.

## Sound while the main window is closed

On a Mac, sound comes from the same ScreenCaptureKit stream as the main picture. While that window is closed,
the host keeps a tiny capture (2×2 pixels, one frame per second) that is never encoded, only for the sound.
On Windows and Linux, sound has a source of its own.

## Not in the first version

- Latency numbers (§3.4) for the extra displays.
- Fitting an extra display to the viewer: they are shown as they are.
- A window for a display that the other computer creates on request (as an extra virtual monitor).
