# Glide for iPhone and iPad

An app that controls a Mac, a Windows PC or a Linux computer from an iPhone or iPad. It is a viewer
only: an iPhone or iPad can't be controlled.

## Goals

- It works with the hosts people have today. Newer ones also take typed text (`KeyExtra` kind 2).
- Touch feels right without a setting: tap, swipe, hold and pinch do what they do elsewhere on iOS.
- One protocol implementation: the app uses `GlideCore`, the same code as the Mac app.
- Most of the code is tested on Linux. A simulator run checks the rest.

Not there yet: files that are copied on one side and pasted on the other, Glide
Cloud, waking a computer, touch as such on the other computer (it arrives as a mouse), and the microphone. The app
announces none of it but touch, which comes with the pen, so a host sends nothing about the rest.

## Parts

| Part | Where | Runs on |
|---|---|---|
| Protocol, crypto, pairing, saved computers, UDP video | `mac/Sources/GlideCore` (shared) | Mac, iOS, Linux (tests) |
| The connection, gestures, zoom, keys, paste, the files and pictures around it | `ios/Kit` (`GlideKit`) | iOS, Mac, Linux (tests) |
| Screens, video layer, Keychain, system input | `ios/Glide` | iOS |
| Video decoder and sound player | `mac/Sources/glide-host/Viewer/{Decoder,SoundPlayer}.swift`, compiled into the app as they are | Mac, iOS |

`ios/Kit/Package.swift` compiles the files of `GlideCore` that a viewer needs, through a symbolic link:
the same files, not copies. `mac/Package.swift` doesn't change. Two files have an `#if os(iOS)`: iOS has no
command line tools to ask (`Tailscale.swift`) and another output unit (`SoundPlayer.swift`).

`GlideKit` never imports UIKit. On Linux, small stand-ins replace Apple's modules: `CryptoKit` is swift-crypto, `Network` a TCP connection over sockets.
The tests then run a real session against `tools/mock_host.py`. The stand-ins are never part of
the app. `DarwinStandIn` has the few file calls that Linux names differently; extended attributes don't exist there, so
the mark of a downloaded file isn't tested. What `GlideCore` asks about files that this computer shows to others
(`ManagedPermissions`, `HostDisks`) is a stub that says no in `Core/NoCloud.swift`: the app shows none.

The Mac's `ViewerSession` holds connection, window and menus in one class. The app doesn't copy it:
`SessionLink` does the connection only, without any interface, on one queue. The Mac app could use it later.

## Connecting

- iOS 17 and later. The identity key is made on the device and kept in the Keychain, for this device only
  (never in a backup or iCloud). The pins and saved computers are in `viewer.json`, as on the Mac.
- Pairing is the usual one: this screen shows six digits. A PC and a Linux computer ask for them, a Mac shows the same
  ones; the question says which. Both sides confirm. The digits fill the screen. *Yes* can be chosen after a second,
  and *No* is the default. Each answer belongs to the attempt that showed those digits. A new attempt starts its own
  one-second wait. If pairing isn't open yet, the app explains how to open it and retries automatically.
- A changed host key stops the connection, as on the Mac.
- Nobody has to say which system the other computer has. An address without a port tries the ports of all three
  (`PortFinder`: Windows 7421, Linux 7422, Mac 7420), and the first answer that counts becomes the connection.
- The first page and *Add a Computer* list the computers that announce `_glide._tcp`. A host does that only while its
  pairing window is open, with its name and port and nothing else. Older ones never do. It is only a hint for the
  address: the six digits decide. One tap connects. *How to start pairing* stays available even after a computer appears.
  After six seconds without a match, the app offers *Search again* and keeps listening. If iOS has denied access,
  it offers *Open Settings* instead. An address saved before pairing succeeded stays eligible for discovery.
- A computer that is saved already isn't added twice: its entry is used, with its key. One that was added by its address
  gets the name that it has itself.
- If it fails, a page says the likely cause and offers one thing to do (`PageWords`). "It may be asleep" only if nothing
  answers at all; a computer that refuses is on. *More help* has only what fits that computer.
- A network that comes back skips the retry countdown. While offline Glide waits for a network, and *Try now*
  can still reach a computer on a local link. A change of address on the same Wi-Fi interface counts too.
  After a network change or a short absence, Glide pings the open connection. If nothing comes back for two
  seconds it tries again. A working stream stays open.
- **In the background** the connection is kept for up to 20 seconds, without drawing, so a quick look at
  another app costs nothing. The 20 seconds include time asleep. Retries wait until a window is visible again.
  Keys are released when the window leaves. If the connection closed, Glide reconnects as soon as the window
  returns and shows the last picture in grey until the new one arrives. The app switcher shows a cover instead of
  the other computer's screen, in the list as in a session.

## From anywhere

The rules, the calls and the tunnel are those of the Mac viewer: [AWAY.md](AWAY.md) and `GlideCore/Away`, without the host's part. `SessionLink`
puts them around its own connection.

- There is no public server. Without a link, own or learned, nothing is contacted.
- **Where the link comes from:** a paired computer names its server when a session starts (PROTOCOL.md §3.9), and that is kept with its key, for
  this computer only. Or the user pastes one under **Settings → From anywhere**. Then it is also offered to a paired computer that has none.
- **The switch** covers both and keeps the link. Saving or removing a link on iOS leaves the switch where it was. The Mac has only *Turn off*, which removes it: on a phone a link is hard to type again. Once saved, only the
  server's name is shown, because the link has the server's key in it. The details of a computer show the server that it named, as *Meeting point*.
- **The address comes first.** The server hears of a connection only when nothing has answered for 0.7 seconds or the address has failed.
  Whichever comes first wins and ends the other. Only a paired computer is called, and nothing is paired this way.
- After a call that failed, Glide waits 3 seconds, later up to 30, before it calls again, and tries the address in between. A tap on *Try now*, another
  network and coming back to the app call at once: on a phone these are the moments when something has changed.
- If both fail, the page says what helps more: usually why the call failed. If the computer never named the server and isn't there, the
  address's error.
- **During such a session** everything is as usual, with Opus for the sound. The numbers say whether it goes directly or through the server. When the device comes into the
  computer's network, the session moves to the direct way. The tunnel's end is never remembered as an address.
- Leaving, the end of the 20 seconds in the background, the switch, and another or no server end the call and the tunnel at once.

## The list

Everything outside a session is the same page: a computer's screen, a few words under it, and at most one blue thing
to do. Black or white behind it, without frames, so that a picture seems to grow into the session.

- The computer used last comes first, then favorites, then the others as they were added. On a phone the first one is
  large and the others are in twos; a very wide one has its own row. A wider window gets rows from edge to edge, as
  even in height as the order allows (`ScreenRows`). With very large text there is one in each row.
- A touch on the picture connects. A touch on the name opens the details: name, address, key, unpair, remove.
- *Didn't answer* and grey: the last real attempt failed. The list itself never asks a computer whether it is there,
  because a host counts a connection that only opens and closes as a failed attempt, and then keeps this device waiting (§2.5).
  It goes away with a connection or another network.
- A screen that Glide has never seen shows the two ribbons of the logo.

### The kept picture

The list shows each computer as it was at the end of the last session. *Keep the last picture* in the settings turns that
off and deletes all of them at once.

- **Never of a lock or sign-in screen** or of a question that Windows protects (`PictureRule`). Only the other computer knows what it shows,
  and it notices a change a moment late. So a picture counts only if the computer has said in this connection that it
  surely shows its desktop (§3.7), and has then answered a ping that left two seconds after the picture was taken, without
  saying anything else before. A computer that doesn't say what it shows gets no picture.
- **What stays possible:** a question for an administrator's password that is an ordinary window there can't be told from other
  windows. And whoever holds the unlocked device sees the pictures. The settings say so.
- **Where:** one JPEG of at most 1200 pixels in width for each computer, on the device only. It can't be read while the device is locked,
  and isn't in a backup (`KeptPictures`). The file's name is a hash of the computer's key.
- **Until when:** the next picture, or until the computer is unpaired, removed or has another key.

## Picture

- **Settings → Quality and sound** sets limits for new sessions. Automatic follows the device’s refresh rate and the picture size below.
  A limit of 30 or 60 fps never exceeds the refresh rate. A width limit of 1920 or 2560 pixels applies to each display, including
  on first connection, after zooming and when reconnecting. Turning off **Use UDP for video** under **Connection** keeps video on TCP.
  **Start muted** and the iPad’s **Fill height in landscape** share the choices made in *More*.
- HEVC or H.264, 4:2:0, over UDP where it works, decoded by VideoToolbox into an
  `AVSampleBufferDisplayLayer`. Zooming and moving change the layer only; nothing is copied.
- If the renderer has no room, only the newest decoded picture waits. A readiness callback shows it
  even if the desktop stops changing. The frame counter counts pictures handed to the renderer.
- In Low Power Mode or when iOS reports serious or critical thermal pressure, Glide asks the host for
  at most 30 fps across the session (the same limit for each display). It restores the original limit
  when both conditions clear. The picture size and zoom stay the same.
- As on the Mac, `VideoBacklog` keeps a decoder that stands still from holding up the connection, on which
  keys, sound and the other computer's answers travel: at most 30 pictures wait; then pictures are left
  out and a whole new one is asked for. The app gives a connection up after 6 s of silence, but a time in which the
  app itself stood still doesn't count as the other computer's silence.
- The initial size asked for is always landscape, also while the phone is held upright: a Mac without a
  monitor makes its display that size. It starts at two thirds of the device's pixels, which gives readable
  text there. If the streamed display is larger, the app asks for as many pixels as the current zoom
  can show, up to 3840 wide and never more than the display has. After zooming out it waits ten seconds
  before it asks for less.
- **Sound** follows the connection as on the Mac: PCM nearby, Opus on a slow or distant one (§3.2). The app announces
  Opus only if iOS gives it a decoder. The windows share one audio session. After a call or an output change, each
  player starts with fresh sound from the computer. If iOS asks Glide to stay paused or headphones disconnect
  without another headset taking over, Glide mutes the open sessions. Choose **More → Sound on** to listen again.
  This leaves the saved mute preference alone.
- **External display:** the picture moves to the monitor, full size, and the device becomes a trackpad
  and keyboard, whatever the fingers do otherwise. For a mouse the device's screen stands for the whole monitor.
- **Split View and Stage Manager** work at every size. Several windows can each hold a session, or show other displays of
  one ([below](#several-displays-at-once)).

## Touch

An iPad starts with direct touch. On a phone a finger covers too much of a small picture to move things under it: there a tap
clicks under the finger, and one moving finger moves the pointer. *Touch mode* in *Settings* and in *More* offers all three ways.
The session menu changes the current session too, and both save the choice for new sessions.

| | iPad: direct touch | iPhone | Trackpad |
|---|---|---|---|
| Tap | click where you tapped | click where you tapped | click at the pointer |
| Tap within 2 s of moving the pointer | | click at the pointer | |
| Tap twice | double-click | double-click | double-click |
| Move one finger | scroll; move the picture while zoomed in | move the pointer | move the pointer |
| Hold, then lift | right-click there | right-click there | right-click |
| Hold, then move | drag | drag | drag |
| Two fingers: tap | right-click | right-click | right-click |
| Two fingers: move | scroll, with momentum | scroll, with momentum | scroll, with momentum |
| Two fingers: pinch | zoom at the fingers | zoom at the fingers | zoom at the pointer |
| Two fingers: pinch the whole picture small | leave | leave | leave |
| Three fingers: tap | show or hide the keyboard | show or hide the keyboard | show or hide the keyboard |

- While a tap clicks at the pointer on an iPhone, the pointer has a ring.
- At the pointer, moving more than five points starts a correction. A tap under the finger allows nine points
  of slip. Pointer acceleration uses the time taken to travel the full first step, including that slip.
- Two fingers are either scrolling or zooming, whichever moves enough first. While zooming, moving both
  fingers moves the picture. The pinch counts from the original distance between the fingers. A third finger
  touching and lifting leaves a scroll or pinch in progress.
- With direct touch a tap clicks at once. In trackpad mode the button stays down for 0.16 seconds, so
  a second touch can turn it into a drag.
- **Pinching leaves only when the picture was whole as the fingers came down.** It gets smaller with the fingers. At
  six tenths a tap can be felt and *Let go to leave* appears; back above seven tenths it doesn't leave any more. From a
  zoomed picture it takes a second pinch, so zooming out never ends a session.
- In trackpad mode the zoomed picture follows the pointer.
- **An upright iPhone starts zoomed in,** because the whole desktop would be a strip with unreadable text: the
  picture fills the height, shows at least three tenths of its width, and starts at the other computer's
  pointer. *Whole picture* in *More* shows all of it, and back. Turning the iPhone
  shows everything. A zoom chosen with the fingers stays until the device is turned.
- **More → Match iPad** remembers a choice for this paired Mac. *Resize this Mac display* asks for
  confirmation before changing the existing desktop. The physical screen may flash and windows
  may move. Glide restores its resolution on disconnect. A real 4:3 mode can leave thin side
  borders around the safe area. *Fit whole desktop* keeps the entire picture in sight, including
  the menu bar and Dock, even on an older Mac or when no suitable mode exists.
  *Fit virtual display* uses the Mac's existing virtual display. When there are physical screens it
  is a separate workspace. Move windows onto it in macOS. To offer one, choose **Add an extra
  virtual display alongside physical displays** on the Mac and reconnect. *Use default zoom*
  returns to the behavior below. A pinch changes only the local view while matched.
- **By default a landscape iPad fills the height** when fitting a wide desktop would leave bars above and below and at least
  two thirds of the width can stay in sight. Swipe sideways to see either edge. A vertical swipe still scrolls
  the remote app. With a mouse, move to the left or right edge. *More → Whole picture* and *Fill height*
  remember the choice on this iPad. A connected monitor still shows the whole desktop.
- The keyboard doesn't make the picture smaller: the picture moves so that the pointer stays in sight.
- **Help:** *Gestures*, in *More* and in the settings, lists them for the chosen way. A test tries every line of it with the
  gesture code.
- **Apple Pencil** is a pen where the other computer takes one (§3.10), with pressure, tilt, the Pencil Pro's rotation, and
  hovering. While it touches, the hand that holds it does nothing. Elsewhere it is a pointer: touching presses the button
  at once, hovering moves the pointer. While the picture is on a monitor it is a finger on the trackpad.
- **Mouse and trackpad on the iPad:** pointer, all buttons and scrolling go straight through. *Capture
  pointer* locks it and sends relative motion, for games and 3D, where the host takes that. A finger on
  the screen or Esc twice gives it back.
- **Hardware keyboard:** keys are sent as keys, not as text. ⌘ and ⌃ are mapped for a PC as in the Mac app.
  iPadOS keeps a few combinations, including ⌘Tab and ⌘Space. The key row offers them.
  Keys held on the keyboard are released when it disconnects or the window loses focus. A modifier held
  on both the keyboard and the row stays down until both let go.

## Game controllers

As on the Mac (§11, [CONTROLLERS.md](CONTROLLERS.md)): `Controllers` reads them away from the main thread, and `SessionLink`
has the rules (`ViewerPads`).

- They play there while the session is in front and no sheet or question is over it. With several windows, only in the one
  used last; two windows of the same session don't interrupt each other. The screen says so again every 0.4 seconds; if it hangs for 2, everything is let go of.
- In the background nothing stays pressed and the motors stop. The other computer keeps the controller until the
  connection ends.
- *Use game controllers on the other computer* in the settings is on at the start. Why one does nothing is said once.

## Keyboard on screen

A row of keys sits above the keyboard: Esc, Tab, Ctrl, Alt, Cmd or Win, and pages with the arrows and F keys.
Ctrl, Alt, Shift and Cmd: a tap holds it for the next key or click, two taps lock it. While one is held, a row above shows
the shortcuts that go with it. Tap Option for a Mac or Ctrl for a PC to move one word at a time or delete
the previous word. Names and symbols follow the other computer. Every page has a button to hide the keyboard.
Hiding it releases the row's modifiers, including locked ones.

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
- Several displays are a list in the bar, in the order in which they stand on the desk. A tap shows another one in the
  same window.

## Several displays at once

*Every display at once* (§13), but only the ones somebody asks for. Nothing opens by itself, also not at the next session: each
picture costs battery, heat and network. Below the list, *Displays* has what the device can do, if the host sends more than one:

- **Open in new window** (iPad). The window belongs to the session of the window it was opened from and has only a small
  bar: keyboard, zoom, and a cross that closes it. Pinching the picture small closes it, too. A display that has a window has a checkmark there, with
  *Show the window* and *Close the window*.
- **Show on this iPad** or iPhone, while a monitor is connected: the monitor keeps its display, and this screen shows
  another one instead of being a trackpad. Fingers then work on the display they touch. The entry again makes it a trackpad.

How it is built:

- **`LinkStreams`** (GlideKit) has the streams, on `SessionLink`'s queue. Which to ask for is decided by `ViewerPanes`, as on the Mac,
  in a mode where only chosen displays get a window. Each has its own decoder, `VideoBacklog`, UDP path and picture size. As soon as there are two, no decoder may hold up the
  connection: one that stands still leaves out its own pictures and asks for a new one.
- **`PictureModel` and `PictureController`** are what all windows have in common: picture, touch, mouse, Pencil, keyboard, zoom. `SessionModel` and
  `SessionController` add the session; `ExtraDisplayModel` and `ExtraDisplayController` add one stream.
- **Input:** positions, pen and touch go with the stream of their window; keys, buttons and the wheel are the session's. Before a click or
  a wheel without a position the pointer comes to that window's display. A drag that leaves a picture goes on where that display's neighbour is,
  if it is shown. Held modifiers count in all windows. The window used last has the game controllers and says `StreamFocus`.
- **The main window takes a display that another one shows:** that one closes. A display that is unplugged takes its window with it.
- **A window nobody sees** has no stream. If only the main window is hidden, its stream pauses and the session stays; the 20 seconds
  begin when none can be seen. The app switcher shows the cover for these windows, too.
- **After a lost connection** the windows wait and get their displays again. If the session ends, or its own window is closed, they close.
- **A window that iOS brings back** finds its session by a number that is only in memory. After the app was ended there is none, and
  the window shows the list of computers.
- With a meeting point all but the main picture stay on TCP, as the protocol says.

## Power and the privacy screen

*More* has what the other computer offers (§12): *Hide the screen*, and *Power* with lock, sleep, sign out, restart and
shut down. The words and rules are the Mac app's (`HostPower`). `SessionLink` keeps the question that is to be asked, and the
session shows it as an alert as soon as no sheet or menu is open.

- An iPhone or iPad can't wake a computer: Apple has to allow an app to send to a whole network. So sleep always asks first.
- After sleep, sign out and shut down nothing is tried again by itself. A page says why, with *Try again*. After a restart
  the app waits for up to 10 minutes.
- "NOT locked" comes from the other computer, not from a tap here. *Lock It Now* can be chosen after a second, and the
  question goes away when that computer shows its lock screen.

## Keyboard shortcuts on the iPad

⌘N adds a computer, ⌘, opens the settings. In a session both go to the other computer.

## Clipboard

Text and pictures, and only when asked. The app connects with clipboard sync off (caps bit 24, §5).
**Copy from** and **Paste** sit together on the session bar. **Copy from** is also under **More**.
Both wait while a copy or paste is in progress. Leaving the app, losing the connection or leaving the remote
desktop for a lock screen cancels pending shortcuts and discards late results.

- **Paste** uses the system's paste button, so iOS never asks. It turns sync on, sends the text, presses ⌘V
  or Ctrl+V a quarter of a second after the text has nearly finished sending and turns sync off again.
  If sending takes more than 20 seconds, Glide skips the shortcut and tells the user.
- **Copy** turns sync on and waits for the host to echo a ping before sending ⌘C or Ctrl+C.
  Glide ignores older replies during that wait. The first text or picture after the keys wins because
  clipboard changes carry no request ID. Glide allows about two seconds for text, puts it on the
  device's clipboard and turns sync off. A change to the device's clipboard during the wait takes precedence.
  Text marked private is only offered on this device and for two minutes.
- **Pictures** go as PNG (`capsPNG`), up to the size that the host names. The paste button takes any picture; `ClipboardImage` turns
  it into a PNG with at most 4096 pixels on the longer side and makes it smaller until it fits. If text is
  there too, the text wins. The keys are pressed only once the picture has left and half a second more. *Copy* then waits up to four seconds.
  A picture from the host is refused before any decoder sees it if it isn't a PNG or has more than 64 million pixels
  (`ClipboardPNG`). One marked private is treated like private text.
- With an older host there is neither. One without pictures still takes text.

## Files

The app says `files` in its hello, but not the parts it doesn't have (`secureScreens`, `viewerFileClip`).
Sending, receiving, going on after a lost connection and the folders are `ViewerFiles`, `KeptTransfers` and `FileBrowser` from
`GlideCore`, as on the Mac. `LinkFiles.swift` connects them to `SessionLink`.

- **More → Files** has *Send files…*, *Send photos…*, *Browse* with the computer's name, and *Received files*. What the host doesn't
  take isn't there. *Received files* is in the settings, too, so it works without a session.
- **What is sent** is copied first, into a folder of the app's own (`DropFolder`), and deleted when the transfer has ended. So the right to
  read a picked file is given back at once, and a transfer can go on later with the same bytes. Within the device's own
  storage such a copy takes no room. The photo picker gives only what was picked and needs no permission.
- **What arrives** is in `Application Support/Glide/Received`: not in a backup, readable after the first unlock, and kept until somebody deletes
  it. The share sheet opens it or saves it elsewhere. As with the other viewers, a paired host can send files unasked. Nothing is opened by itself.
- **Browse** shows the other computer's folders in a sheet: download files and folders, send into the open folder, make a folder. The
  numbers of folders count for one connection only. So what was picked for a folder isn't sent if the connection changed meanwhile.
- **A pill** at the bottom shows the progress, with a cross that cancels. Another one says what arrived; it goes after 15 seconds,
  or stays while VoiceOver is on.
- While a sheet is open, keys, mouse and game controllers stay in the app, and held keys are released.
- **In the background** a transfer goes on for the 20 seconds that the connection is kept. After that it waits, and goes on at
  return if the host can (§6.9). Leaving the session ends it.
- The search for a direct way waits while files move.

## Look

Plain black or white, the system font, and Glide's blue (`brand/tokens.json`) only for the one thing to do. The session is
edge to edge. **A handle at the edge** can be pulled along it and to the other side; pulled inward or tapped, it is a bar with the keyboard, copy, paste, the displays,
*More*, and the cross that leaves. At the first session the bar is open and then slides into its handle. VoiceOver labels on every control,
and their names on a long press with large text. Dynamic Type everywhere, reduced motion respected.

## App Store content

Privacy manifest without tracking and without collected data, texts for the local network
permission, the icon from `brand/`, draft texts in `ios/AppStore.md`. Xcode Cloud signs and uploads
([ios/README.md](../../ios/README.md#testflight)); the repository has no account, team or key in it.

## Tests

1. `swift test` in `ios/Kit` on Linux: gestures, zoom, keys, paste, and the connection against the
   mock host: pairing, refusal, a changed key, reconnecting, background, pen, game controllers, pictures on the clipboard, files and folders, several displays,
   and from anywhere, with a meeting point inside the test.
2. `.github/workflows/ios.yml`: first the Linux tests, then on one Mac the app in the simulator against the
   mock host, with screenshots as artifacts. Only for changes to the app, or by hand.
3. Not covered by either: how it feels, the system's pickers and share sheet, real decoders and networks (also routers between two homes), Pencil, game controllers, pointer capture, external displays and several windows. That needs a real
   iPhone and iPad.
