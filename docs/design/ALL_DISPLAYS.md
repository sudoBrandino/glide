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
*priority*.

**The main stream stays special.** It carries what belongs to the session, and a viewer or host without this
feature knows nothing else. So its window can be closed only by pausing it (`StreamClose(0)`).

**A display is in one stream at most.** Windows refuses a second capture of the same display in one program,
and nobody needs it.

**The host decides what to give up, and measures it.** Encoders limit sessions (NVIDIA's consumer cards) and
pixels per second, and neither can be asked reliably. So there is only a generous ceiling (§13, *Limits*).
Below it, every stream starts at full rate, and when the display in use comes up short, the others step down
(§13, *When it gets tight*).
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
costs nothing. If a decoder can't start, that window falls back like the main one does today.

**The pointer** goes to the window under it, so that moving between windows just works. During a drag, the
window where it began keeps getting the pointer. Windows and macOS say which window is under it. Wayland
doesn't, so the viewer there computes it from the other computer's own arrangement (*crossing rule*). So do
the others where no window of the session is under the pointer.

**Full screen** is for all windows together: they take the viewer's monitors in the arrangement that comes
closest (*arranging rule*). Displays without a monitor keep a window. Leaving full screen in one leaves it
in all.

**What is remembered:** *Show all displays*, for each computer. A window that was closed stays closed until
the end of the session, and across a reconnect; choosing the display in the menu opens it again.

**Choosing a display** while all are shown (menu, shortcuts) brings its window to the front. It doesn't
switch anything.

## Security

`StreamData` hides one message in another. So there is a short list of what may be inside, and the decoder
drops everything else before anyone sees it: keys, clicks, clipboard, files, pairing, power, secure screens
and whatever comes later. Pointer moves are the only input on the list, and the permission check and the
block while the PC shows a prompt or its lock screen apply to them. Every type is tested in both directions,
and the fuzz tests cover the envelope.

A viewer can ask for many captures at once. The host has limits for their number, their pixels per second
and what waits for each (§13, *Limits*), and refuses the rest.

## Sound while the main window is closed

On a Mac, sound comes from the same ScreenCaptureKit stream as the main picture. While that window is closed,
the host keeps a tiny capture (2×2 pixels, one frame per second) that is never encoded, only for the sound.
On Windows and Linux, sound has a source of its own.

## Not in the first version

- Latency numbers (§3.4) for the extra displays.
- The Mac's display mode for extra displays: they are shown as they are.
- A window for a display that the other computer creates on request (as an extra virtual monitor).
