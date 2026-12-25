# Glide for iPhone and iPad

An app that controls a Mac, a Windows PC or a Linux computer from an iPhone or iPad. It is a viewer
only: an iPhone or iPad can't be controlled.

## Goals

- It works with the hosts people have today. Newer ones also take typed text (`KeyExtra` kind 2).
- Touch feels right without a setting: tap, swipe, hold and pinch do what they do elsewhere on iOS.
- One protocol implementation: the app uses `GlideCore`, the same code as the Mac app.
- Most of the code is tested on Linux. A simulator run checks the rest.

Not in the first version: files, pictures on the clipboard, several displays at once, a meeting point, Glide
Cloud, game controllers, power commands and the privacy screen, touch and the pen as such on the other
computer (both arrive as a mouse), and the microphone. The app doesn't announce any of it, so a host sends nothing about it.

## Parts

| Part | Where | Runs on |
|---|---|---|
| Protocol, crypto, pairing, saved computers, UDP video | `mac/Sources/GlideCore` (shared) | Mac, iOS, Linux (tests) |
| The connection, gestures, zoom, keys, paste | `ios/Kit` (`GlideKit`) | iOS, Mac, Linux (tests) |
| Screens, video layer, Keychain, system input | `ios/Glide` | iOS |
| Video decoder and sound player | `mac/Sources/glide-host/Viewer/{Decoder,SoundPlayer}.swift`, compiled into the app as they are | Mac, iOS |

`ios/Kit/Package.swift` compiles the files of `GlideCore` that a viewer needs, through a symbolic link:
the same files, not copies. `mac/Package.swift` doesn't change. Two files have an `#if os(iOS)`: iOS has no
command line tools to ask (`Tailscale.swift`) and another output unit (`SoundPlayer.swift`).

`GlideKit` never imports UIKit. On Linux, small stand-ins replace Apple's modules: `CryptoKit` is swift-crypto, `Network` a TCP connection over sockets.
The tests then run a real session against `tools/mock_host.py`. The stand-ins are never part of
the app.

The Mac's `ViewerSession` holds connection, window and menus in one class. The app doesn't copy it:
`SessionLink` does the connection only, without any interface, on one queue. The Mac app could use it later.

## Connecting

- iOS 17 and later. The identity key is made on the device and kept in the Keychain, for this device only
  (never in a backup or iCloud). The pins and saved computers are in `viewer.json`, as on the Mac.
- Pairing is the usual one: both screens show six digits, both sides confirm. *Codes match* can be
  chosen after a second. Cancel is the default.
- A changed host key stops the connection, as on the Mac.
- An address without a port tries the port of the chosen system: Mac 7420, Windows 7421, Linux 7422.
- *Add a Computer* first lists the computers that announce `_glide._tcp`, and the address field comes below.
  A host does that only while its pairing window is open, with its name and port and nothing else. Older ones
  never do, and the empty list says what to do there. It is only a hint for the address: the six digits
  decide. One tap connects. If the port isn't one of the three above, the form is filled in and asks for the system.
- How to start pairing on the other computer stands right above the address field, so that it stays in sight with
  the keyboard open. The keyboard doesn't open by itself.
- A computer that is saved already isn't added twice: its entry is used, with its key.
- While it waits to try again, a network that comes back is used at once, without the countdown. Without any
  network it says so.
- **In the background** the connection is kept for up to 20 seconds, without drawing, so a quick look at
  another app costs nothing. Then it is closed and all keys are released. Coming back connects again at once,
  with the last picture dimmed until the new one is there. The app switcher shows a cover instead of
  the other computer's screen.

## Picture

- HEVC or H.264, 4:2:0, over UDP where it works, decoded by VideoToolbox into an
  `AVSampleBufferDisplayLayer`. Zooming and moving change the layer only; nothing is copied.
- As on the Mac, `VideoBacklog` keeps a decoder that stands still from holding up the connection, on which
  keys, sound and the other computer's answers travel: at most 30 pictures wait; then pictures are left
  out and a whole new one is asked for. The app gives a connection up after 6 s of silence, but a time in which the
  app itself stood still doesn't count as the other computer's silence.
- The size asked for is always landscape, also while the phone is held upright: a Mac without a
  monitor makes its display that size. It starts at two thirds of the device's pixels, which gives readable
  text there. If the streamed display is larger, the app asks for as many pixels as the current zoom
  can show, up to 3840 wide and never more than the display has. After zooming out it waits ten seconds
  before it asks for less.
- **Sound** follows the connection as on the Mac: PCM nearby, Opus on a slow or distant one (§3.2). The app announces
  Opus only if iOS gives it a decoder.
- **External display:** the picture moves to the monitor, full size, and the device becomes a trackpad
  and keyboard.
- **Split View and Stage Manager** work at every size. Several windows can each hold a session.

## Touch

Two modes, switched by one button. A phone starts as a trackpad, an iPad with direct touch. The choice is
remembered.

| | Direct touch | Trackpad |
|---|---|---|
| Tap | click where you tapped | click at the pointer |
| Tap twice | double-click | double-click |
| Move one finger | scroll; move the picture while zoomed in | move the pointer |
| Hold, then lift | right-click there | right-click |
| Hold, then move | drag | drag |
| Tap, then touch and move | move, as with one finger | drag |
| Two fingers: tap | right-click | right-click |
| Two fingers: move | scroll, with momentum | scroll, with momentum |
| Two fingers: pinch | zoom at the fingers | zoom at the pointer |
| Three fingers: tap | show or hide the keyboard | show or hide the keyboard |

- Two fingers are either scrolling or zooming, whichever moves enough first. While zooming, moving both
  fingers moves the picture.
- With direct touch a tap clicks at once. In trackpad mode the button stays down for 0.16 seconds, so
  a second touch can turn it into a drag.
- In trackpad mode the zoomed picture follows the pointer.
- **An upright iPhone starts zoomed in,** because the whole desktop would be a strip with unreadable text: the
  picture fills the height, shows at least three tenths of its width, and starts at the other computer's
  pointer. A round button next to the Glide button leads to the whole picture and back. Turning the iPhone
  shows everything. A zoom chosen with the fingers stays until the device is turned.
- The keyboard doesn't make the picture smaller: the picture moves so that the pointer stays in sight.
- **Help:** the first session shows these gestures as a card, for the chosen mode; later it is in the
  panel (*Touch Help*). A test tries every line of it with the gesture code.
  The card comes back in the next session until it was closed with *Got It*.
- **Apple Pencil** is always a pointer: touching presses the button at once, hovering moves the pointer.
- **Mouse and trackpad on the iPad:** pointer, all buttons and scrolling go straight through. *Capture
  pointer* locks it and sends relative motion, for games and 3D, where the host takes that. A finger on
  the screen or Esc twice gives it back.
- **Hardware keyboard:** keys are sent as keys, not as text. ⌘ and ⌃ are mapped for a PC as in the Mac app.
  iPadOS keeps a few combinations (⌘Tab, ⌘Space, ⌘H); the key row offers them.

## Keyboard on screen

A row of keys sits above the keyboard: Esc, Tab, Ctrl, Alt, Cmd or Win, arrows, F keys and shortcuts of
the other system. Ctrl, Alt, Shift and Cmd: a tap holds it for the next key or click, two taps lock it. Names
and symbols follow the other computer.

While the other computer shows a lock screen or an administrator's question, the keyboard counts as a password
field: iOS then shows its own keyboard, not one from another maker, and offers no dictation. The app can't
know about password fields elsewhere on that screen.

Typed characters go as text (`KeyExtra` kind 2, §3.6) to a host that takes it (`InputCaps` bit 4), so its keyboard
layout doesn't matter. An older host, and GNOME and KDE so far, get keys of a US layout instead: with another layout there some letters are
wrong, and "ß" or "字" can't be typed. Then the app says so and offers Paste; the first letter sent this way brings a short note, once. Shortcuts are always keys.

## Other computer waits, is locked, or has several displays

- Some Linux desktops ask somebody there before they show anything. Until then the connection stands without a
  picture. After three seconds the app says so; there is no time limit.
- A Mac or Linux computer that is locked can be unlocked from here (§3.7). A line at the top says so, with a button
  for the keyboard. A Windows lock screen takes no input from away, so nothing invites a password there.
- Several displays are drawn as they stand on the desk, and a tap chooses one. If two show the same, or one
  would be too small for a finger, and with very large text, there is a list instead.

## Keyboard shortcuts on the iPad

⌘N adds a computer, ⌘, opens the settings. In a session both go to the other computer.

## Clipboard

Text only, and only when asked. The app connects with clipboard sync off (caps bit 24, §5):

- **Paste** uses the system's paste button, so iOS never asks. It turns sync on, sends the text, presses ⌘V
  or Ctrl+V a quarter of a second later and turns sync off again. Hosts apply a clipboard a moment after they get it.
- **Copy** turns sync on, presses ⌘C or Ctrl+C, waits up to two seconds for the text, puts it on the
  device's clipboard and turns sync off. Text marked private is only offered on this device and for two minutes.
- With an older host there is neither.

## Look

Glide's own colors from `brand/tokens.json`, the system font, dark and light. The session is
edge to edge; one small button, which can be dragged along the edges, opens a panel with everything else. VoiceOver labels on every control,
Dynamic Type in all lists, reduced motion respected.

## App Store content

Privacy manifest without tracking and without collected data, texts for the local network
permission, the icon from `brand/`, draft texts in `ios/AppStore.md`. Xcode Cloud signs and uploads
([ios/README.md](../../ios/README.md#testflight)); the repository has no account, team or key in it.

## Tests

1. `swift test` in `ios/Kit` on Linux: gestures, zoom, keys, paste, and the connection against the
   mock host: pairing, refusal, a changed key, reconnecting, background.
2. `.github/workflows/ios.yml`: first the Linux tests, then on one Mac the app in the simulator against the
   mock host, with screenshots as artifacts. Only for changes to the app, or by hand.
3. Not covered by either: how it feels, real decoders and networks, Pencil, pointer capture and external displays. That needs a real
   iPhone and iPad.
