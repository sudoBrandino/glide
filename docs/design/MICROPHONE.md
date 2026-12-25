# Your microphone on the computer you control

For calls and dictation: programs on the computer you control can use the microphone of the one you sit at. The messages are in
[PROTOCOL.md §14](../PROTOCOL.md#14-microphone-v125), what it means for privacy in [THREAT_MODEL.md](../THREAT_MODEL.md#microphone).

| | lends its microphone | takes one |
|---|---|---|
| Linux | yes | **yes** (PipeWire) |
| Windows | yes | no: needs a signed driver |
| Mac | yes | no: needs a second, separately installed part |

A computer that takes none doesn't offer it, and the menu of the other one doesn't show it. There is no
half solution, such as playing the voice through the speakers or asking for somebody else's virtual cable.

## Linux: how it works

PipeWire lets an ordinary program add a source that others can record from. Glide does that when the person at the viewer turns
the microphone on, and removes it when it is off. It needs no driver, no rights and no setup.

- Programs that use "the" microphone take it by itself, unless the user has chosen one: its priority (3000) is above that of
  devices (about 2000). It was turned on to be used.
- A notification says whose microphone is on, and whether a program is listening. **Turn off** in it ends it. If somebody
  closes the notification, it comes back when a program starts to record. On a desktop without notifications, or whose notifications have
  no buttons, Glide refuses the microphone, because nobody there could see that it is on and end it.
- On a desktop that asks the person there first (GNOME, KDE and others through the portal), the microphone is offered once they have
  allowed the viewer to control the computer, and ends with that permission. Permission to watch isn't enough.
- The privacy screen (PROTOCOL.md §12.4) covers the notification like everything else on the screen. The microphone goes on: it is
  the voice of whoever hid the screen, for programs, and doesn't come out of the speakers there.
- The viewer opens its own microphone only while a program records. A Linux viewer shows a notification of the same kind meanwhile:
  Glide's window may be out of sight, and Linux desktops have no sign of their own to rely on.
- A Linux viewer records from the microphone the desktop has chosen, but never from one that Glide added there: otherwise it would
  pass on the voice of whoever controls it. If there is no other, it has no microphone.
- It goes off when the viewer's computer is locked, and "can't tell" counts as locked. Hyprland, GNOME and KDE tell Glide.
  On other desktops a Linux viewer can't lend its microphone. On Windows, a protected screen (the prompt for
  administrator rights) that stays for more than two seconds ends it too: Glide can't tell that screen from the lock screen.

## Windows: what it would take

Windows has no way for an ordinary program to add a microphone. Programs list the audio endpoints that drivers provide, so it takes
a **kernel driver** for a virtual audio device, usually made from Microsoft's sample
[SYSVAD](https://learn.microsoft.com/en-us/windows-hardware/drivers/samples/audio-device-driver-samples) (MS-PL).

1. The driver: a capture endpoint, and a private way for Glide to feed it. About four to six weeks including tests with sleep,
   several users, updates and removal. A mistake in it stops the whole computer.
2. Signing: Windows only loads kernel drivers signed by Microsoft. That needs a Partner Center hardware account, and
   [an EV code signing certificate](https://learn.microsoft.com/en-us/windows-hardware/drivers/dashboard/code-signing-reqs) for it,
   which is sold to registered organizations and costs a few hundred dollars a year.
3. [Attestation signing](https://learn.microsoft.com/en-us/windows-hardware/drivers/dashboard/code-signing-attestation) is then
   free and enough for Windows 10 and 11, but not for Windows Update or Windows Server. For those the driver has to pass Microsoft's
   lab kit (HLK).
4. An installer step with administrator rights. The Microsoft Store version of Glide can't bring a driver along.

Depending on another product's virtual cable was ruled out: the free ones may not be passed on with Glide, and users would have to set
up two devices by hand.

## Mac: what it would take

macOS needs no kernel driver for this, but an **audio server plug-in**: a bundle in `/Library/Audio/Plug-Ins/HAL` that the
system's `coreaudiod` loads ([Apple](https://developer.apple.com/documentation/coreaudio/creating-an-audio-server-driver-plug-in)).

1. The plug-in: a virtual input device, and a way for Glide to feed it (it runs in a sandbox of the system's). About two to three weeks,
   from scratch or on [libASPL](https://github.com/gavv/libASPL) (MIT). [BlackHole](https://github.com/ExistentialAudio/BlackHole)
   is GPL-3 and can't go into Glide.
2. Signing: a Developer ID and notarization, as for the app. Apple describes no special entitlement for it. That newer versions of
   macOS also load it without a paid membership's signature isn't certain, so builds from source may lack it.
3. An installer step with an administrator's password, and a restart of `coreaudiod`, which interrupts all sound for a moment.
   Drag-and-drop and Homebrew installs of the app can't do that by themselves. The uninstaller has to remove it.
4. A sign on the Mac while it is on, as on Linux: the menu-bar item exists already.

The Mac is the cheaper of the two, and the only one without a new yearly cost.

## Not done

- **Echo.** Speakers next to the microphone can send the remote sound back to a call. The Windows viewer asks Windows for the
  microphone as a call does, so its echo cancellation applies where the PC has one. The Mac and Linux viewers have none. The guides
  recommend headphones.
- **Choosing a microphone in Glide.** It is always the system's current one, also when that changes.
- **Glide Cloud sessions** have none (PROTOCOL.md §14, rule 7).
