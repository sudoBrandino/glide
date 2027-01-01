# Design: Glide for Linux

Status: **accepted, in progress**. The host shows and controls an Omarchy desktop (shared-memory
capture, software H.264, input, cursor, clipboard, sound, lock state) and starts at login; it is
built with the cargo feature `linux-desktop`. Facts marked ✔ were read in the source or package data
of the named version on 2026-12-23, and the Hyprland protocols were also seen on a running Omarchy
4.6.2. Facts marked ◻ still need a check on a real NVIDIA card ([GPU test list](#gpu-test-list)).

Glide will run on Linux in both roles: the **host** (this computer is controlled) and the **viewer**
(this computer controls another). Omarchy comes first, then GNOME and KDE on current Ubuntu and
Fedora. NVIDIA comes first, then AMD and Intel. X11 sessions are out of scope.

The wire format doesn't change. Linux code goes into the existing Rust crate in `windows/`, in
`src/host/linux/` and `src/linux/`, next to `src/host/win/` and `src/win/`.

## Order: the host first

1. **Host on Omarchy.** Picture, keyboard and mouse, cursor, pairing. Then sound, clipboard and
   start at login.
2. **Viewer on Omarchy.** Window, hardware decoding, input, sound, clipboard.
3. **Package**, install instructions, and Linux build and tests in CI. An unpublished package is
   built from step 1 on, because that is how it gets onto the test machine.
4. Files, display picker, sharp mode. Then GNOME
   and KDE.

The host goes first for three reasons:

- It is smaller. Handshake, pairing, trust, message checks and the listener already build and pass
  their tests on Linux. The Windows viewer's window code is about five times the size of the
  Windows host's session code.
- The Mac viewer exists already, so a Linux host is useful on its own.
- The viewer needs a host to test against. With the Linux host done, the whole loop runs inside one
  virtual machine, without Brandon's computers.

## Target system

Omarchy 4.6.2 (2026-12-22) ✔: Hyprland 0.57.2, FFmpeg 9.1, PipeWire 1.6.12, NVIDIA driver
620.85 with the open kernel modules for the RTX 50 series, `ufw` blocking incoming connections,
and an encrypted disk. The first real machine has an RTX 5070 Ti and a 3840×2160 HDR display at
150% scale.

## What each part uses

| Part | Hyprland (Omarchy) | GNOME and KDE |
|---|---|---|
| Capture | `ext-image-copy-capture-v1` with dmabuf ✔ | ScreenCast portal, frames over PipeWire |
| Cursor | the same protocol's cursor session: shape, position, hotspot ✔ | cursor metadata in the PipeWire stream |
| Input | `zwp_virtual_keyboard_v1`, `zwlr_virtual_pointer_v1` ✔ | RemoteDesktop portal with libei |
| Clipboard | `ext-data-control-v1` ✔ | the portal's Clipboard interface |
| Consent | Glide's own switch and pairing | plus the desktop's own permission dialog |
| Encode and decode, sound, window, network, trust | shared | shared |

Hyprland's portal (1.5.0) has ScreenCast but **no RemoteDesktop** ✔. The portal route therefore
can't control a Hyprland desktop, and two input backends are needed.

**Host, picture.** Capture buffer → Vulkan (imported dmabuf) → a compute shader scales and converts
to NV12 → encoder.

- Hyprland reports a capture as ready only once its GPU work has finished ✔, so the host
  needs no fence of its own for the import.
- Hyprland marks the whole picture as changed on every frame ✔. Patch rectangles for sharp mode
  will need our own comparison, as on the Mac.
- For clients that don't use colour management, Hyprland converts an HDR desktop to sRGB during
  capture ✔. The first version uses that and sends 8-bit SDR. How it looks: ◻.

**Host, cursor.** The viewer normally draws the pointer itself, so it moves without the video's delay.
For that it needs the cursor's picture. Hyprland 0.57.2 gives the right position and says when the
cursor changes, but every picture is empty
([hyprwm/Hyprland#15895](https://github.com/hyprwm/Hyprland/issues/15895)) ✔. The host finds the
picture itself (`host/linux/theme.rs`):

- After a change it captures a small region around the pointer, with the cursor in it. The desktop
  paints it into that copy only.
- It compares the region with the cursors of the installed Xcursor themes, drawn the way Hyprland
  draws them. A cursor's opaque pixels don't depend on what is behind it, so this works over a video
  and while the mouse moves. An answer needs every pixel to fit and enough contrast.
- If nothing fits, the pointer stayed inside the region, and a second capture without the cursor is the
  same, the cursor is hidden.
- After two looks without an answer the cursor goes back into the video. That happens with cursors an
  app draws itself, with themes that aren't on this computer, and with Hyprland's own `hyprcursor`
  format, which Glide doesn't read.

A session starts with the cursor painted into the video and the viewer's pointer hidden, and changes
over once the picture is known. The cursor stays in the video for as long as the desktop draws it into
the screen itself, as Hyprland does without hardware cursors. There are never two cursors.

Right shapes and hotspots at scales 1, 1.25, 1.5, 1.6 and 2 ✔. Comparing takes up to 1 ms, and the
first time up to 120 ms to read the theme ✔. The viewer has a new shape 100 to 200 ms after the change
in the virtual machine, nearly all of it Hyprland drawing without a GPU ✔.

The cause is in Hyprland's `CCursorshareSession::render` (`src/screenshare/CursorshareSession.cpp`),
still on its main branch on 2026-12-23: it draws only a cursor that has both a buffer and a surface. A
theme's cursor has no surface, and an app's has no buffer. Glide works around it and sends no fix:
Hyprland accepts neither pull requests from people it hasn't vouched for nor any that an AI submits or
describes.

**Codecs.** FFmpeg's libavcodec, in both roles:

| Hardware | Encode | Decode |
|---|---|---|
| NVIDIA (first) | NVENC, fed through CUDA memory shared with Vulkan | Vulkan Video, else NVDEC |
| AMD, Intel (next) | VA-API | Vulkan Video, else VA-API |
| None (and the virtual machine) | software H.264 | software |

One library covers every row, and the software row is what makes the virtual machine useful. If
FFmpeg adds more than 1 ms per frame over NVENC's own interface on the real card, the NVIDIA
encoder calls NVENC directly instead ◻. Vulkan Video encoding is newer; it gets measured as well,
since it could replace both hardware rows.

**Viewer.** See [LINUX_VIEWER.md](LINUX_VIEWER.md). `presentation-time` gives the real time each frame
reached the screen, and tearing control is available for the lowest latency.

**Scaling.** The host sends physical pixels: 3840×2160 at 150% is a 3840×2160 picture with
`scale` 1.5. The viewer uses `fractional-scale-v1` and `viewporter`, so one video pixel is one
screen pixel.

**Keyboard.** The protocol carries key positions (USB HID), not characters. The host sends them
with the desktop's current layout, so the layout in use on the Linux computer applies, as on the
other platforms. The viewer sends positions, and asks for `keyboard-shortcuts-inhibit` while it has
captured the keyboard: Super+1 then reaches the remote computer instead of switching workspaces.
The user can always release the capture with Glide's own shortcut.

**Sound.** PipeWire directly, for the default output's monitor (host) and playback (viewer). The host
asks for 10 ms at a time, one frame on the wire. PipeWire moves the capture along when another output
becomes the default, and the host reconnects when PipeWire restarts ✔ (tested). In a virtual machine
PipeWire hands over at least 1024 samples (21 ms) at once ✔, so the delay has to be measured on a real
computer.

**Clipboard.** `ext-data-control-v1` reads and sets the clipboard without a focused window. Password
managers mark secrets with the type `x-kde-passwordManagerHint` and the value `secret`; Omarchy's own
clipboard history skips such items ✔. Glide treats an offer with that type as concealed:

- It follows PROTOCOL.md §5. By default the item isn't sent. With "sync secrets" on, it goes only to a
  peer that negotiated clipboard privacy, marked concealed.
- A concealed item that arrives is set together with the same hint, so clipboard histories here skip
  it too. A clear empties the clipboard only if it still holds what this session put there.
- The type alone is enough, whatever its value: when in doubt, it is a secret.
- On Wayland the app that content was copied in hands it out on every paste, so the clipboard empties
  when that app closes. The viewer then keeps ordinary content and only loses secrets (PROTOCOL.md
  §5). For what the viewer copied, that app is Glide: it keeps handing the content out after the
  session, until something else is copied.
- Files copied on the other computer are offered as paths (`text/uri-list` and GNOME's own list), because no
  file manager takes files that are only promised. The paths lead into a read-only FUSE file system of Glide's,
  mounted by `fusermount3` under `$XDG_RUNTIME_DIR/glide` without `allow_other`. The host's service has
  `NoNewPrivileges`, which stops that helper, so there the user's systemd starts it. The offer carries the
  secret hint, so that histories don't keep paths that lead nowhere later.
- Omarchy's clipboard history puts content back a moment after its app closed ✔. Glide doesn't take
  that for a new copy.
- KeePassXC sets the hint ✔. A search of Bitwarden's source didn't find it, so what Bitwarden,
  1Password and the browsers' own password managers set has to be tested in the virtual machine. A
  manager that marks nothing can't be recognised, and the user guide has to say so.

**Idle and lock.** The viewer holds an idle inhibitor while a session is visible. On the host,
input from the viewer counts as activity. What the screen shows is reported with `HostState`
(PROTOCOL.md §3.7). Seen on Omarchy ✔:

- **Locked:** Hyprland says so (`hyprctl locked`; logind's `LockedHint` stays "no"). The lock screen
  is captured and takes the viewer's input, so a remote user can unlock it with the password. The
  viewer is told `{2, 3}`: lock screen, shown and controllable.
- **Another session in front** (another virtual terminal): logind knows whose session is at the seat.
  The viewer is told `{4, 0}`, and `{0, 3}` when its own session is back.
- **Display asleep:** the desktop then has no pictures at all. The host wakes the display when a viewer
  connects or does something (`wlr-output-power-management`). It goes to sleep again as it would for
  someone in front of it.

**Displays.** The viewer picks the display it sees (PROTOCOL.md §3.5).

- Names and numbers come from the monitor's EDID (`/sys/class/drm/*/edid`), so a monitor has the
  same vendor and model numbers here as on a Windows host. A display without one, such as a virtual
  display, has the desktop's name for it (`HEADLESS-2`).
- Wayland has no main display that a program could ask for. Automatic is the one at the desktop's top
  left.
- `x` and `y` are Hyprland's own coordinates, which count scaled pixels. Viewers only sort by them.
- Seen with a second, virtual display ✔: picking it, the pointer on it, unplugging it while it is
  streamed (the first one is back in 0.1 s), and plugging it in again. Not yet with two real monitors.

**Theme.** Omarchy keeps the current theme's colours in
`~/.local/state/omarchy/current/theme/colors.toml` ✔. The app UI can read accent,
background and foreground from it. That waits for the toolkit decision.

## Security

The same rules as on the other platforms:

- Off by default: no listening socket until the user turns it on.
- Noise pairing with the 6-digit code on both screens, and pinned keys.
- The host keeps keys and settings in `~/.config/glide`. The viewer also honors `XDG_CONFIG_HOME`.
  Both honor `GLIDE_CONFIG_DIR`. The signing key loader accepts a user-owned folder that nobody
  else can write to, including a linked folder. It tightens a restored regular signing key to
  0600 on the open file and checks the result. It refuses links and files owned by another user.
- No root service and no setuid program. Capture and input are the compositor's own protocols, as
  the logged-in user.
- Start at login is a systemd **user** service tied to the graphical session
  (`packaging/linux/glide-host.service`). Turning the host on is enabling that service: there is no
  second switch that could disagree.
- Pairing needs a person at both computers. `glide host pair` asks for the code the other computer
  shows, never shows it itself, and refuses to run without a terminal. When it ends, pairing closes.

**The commands**, until there is an app window: `glide host on`, `off`, `pair`, `paired`, `unpair` and
`status`. They talk to the service over a socket in the user's runtime folder
(`windows/src/linux/socket.rs`), with the same messages as the Windows app and its host
(`windows/src/ipc.rs`). The app window will take their place on that socket.

**Firewall.** Omarchy blocks incoming connections ✔, so the port has to be opened once. That needs
the administrator password. The package never opens anything itself.

- **First version:** turning on the host shows the exact command, limited to private networks and
  Tailscale.
- **In the window:** a button. polkit asks for the administrator's password each time, and only the
  package's own `/usr/lib/glide/allow-firewall PORT` runs as administrator. It calls ufw for the fixed private
  networks and Tailscale, nothing else. ufw's rules can't be read without the password, so until Glide was
  allowed or a paired computer has connected from outside, the page says that others may not get through yet.
  Connections through Tailscale don't count for that: its own rules come before ufw's.
- **UDP video needs no rule of its own:** the host sends the first datagram, and ufw lets the answers in as part
  of that exchange. Checked on Omarchy with ufw on and only the six TCP rules: the session used UDP.

**Hyprland's own permissions.** Omarchy leaves `enforce_permissions` off ✔, which means any program
of the user can capture the screen or type. Glide doesn't widen that. If a user turns enforcement
on, Hyprland asks them about Glide.

**Limits to document:**

- After a restart nobody can connect until the disk is unlocked and someone has logged in. A PC
  can't be restarted into Omarchy remotely unless its owner chose Omarchy's Passwordless login.
- Nothing can be captured before login.

## Dual boot: one PC, two systems

A PC with Windows and Omarchy has one network address and two Glide identities, because each system
has its own key. A pin is stored per `address:port`. If both systems used the same port, the Mac
would show "HOST KEY CHANGED … could be an impersonation attempt" on every switch.

**With no change to the handshake:** the Linux host listens on **7422** by default
(Mac 7420, Windows 7421). Each system then has its own pin on the Mac. The user pairs once with
each, and neither pairing disturbs the other. Over Tailscale the two systems are separate devices
with separate names anyway.

**On the Mac,** in a pull request of its own:

- The saved computer gets the platform "Linux", and a typed address without a port tries 7421
  and 7422, so nobody has to know the port.
- When a saved PC's system doesn't answer but the other port does, an open port proves nothing about
  who is there. If that port already has a pin, Glide connects and the pinned key decides. If not, it
  says that the PC **may** be running another system and offers to pair.

**What doesn't change:** one pin per address and port. A different key on the same port is still
"HOST KEY CHANGED", worded as strongly as today and with no shortcut to accept it: a calmer sentence
there would help an impostor. The viewer still stops before it reveals its own key.

The new default port is one line in `PROTOCOL.md`.

## Licenses

Glide's code stays MIT, and no GPL or AGPL code is copied. New crates are MIT, Apache-2.0, BSD or
WTFPL.

FFmpeg needs care. Glide links to the system's copy and doesn't ship it in the Arch package. Arch
builds FFmpeg with GPL parts ✔. MIT code may link to that, and Glide's own source stays MIT. A
portable tarball can't rely on the system's FFmpeg version (Arch has 9.1, Ubuntu 26.04 has 8.0 ✔),
so it would carry an LGPL build without x264 and x265.

## Packages

1. **Arch:** `packaging/linux/arch/PKGBUILD` (done), and later a built package with checksum on each
   GitHub release. It is called `glide-remote-desktop`, because Arch's `glide` is a media player with
   the same `/usr/bin/glide` ✔.

   Arch is a rolling release, and a program built for one FFmpeg major version doesn't start with the
   next. The package therefore depends on the exact library versions (today
   `libavcodec.so=63-64`, `libavutil.so=61-64` ✔), so pacman refuses the FFmpeg update instead of
   leaving Glide unable to start. A refused update also blocks the user's whole system update, so
   rebuilds must be quick: a daily CI job compares Arch's stable and testing versions with the ones the
   last release was built for, and builds and tests a new package revision as soon as testing moves.
2. **Portable tarball** with its own LGPL FFmpeg.
3. **.deb**, then Flatpak. Flatpak is a good fit for GNOME and KDE, which use portals anyway. It is a
   poor fit for the Hyprland host, whose protocols sandboxes may block.

AUR and Flathub files are prepared, not published. Publishing needs Brandon's accounts.

## Latency

Latency is measured from the first picture on, with what exists: `FrameTiming` per frame, and the
block-code test pattern for glass-to-glass ([LATENCY.md](../LATENCY.md)). Every stage gets the same
name as on the other platforms.

The virtual machine has no GPU, so its numbers only show whether a change made things better or
worse. The first target on the RTX 5070 Ti at 3840×2160 and 60 fps is capture to encoded under
10 ms at the median (the Mac host needs about 24 ms) ◻.

## Testing

**Virtual machine:** Omarchy's own ready-made test image for 4.6.2, checksum verified, with at most
6 cores and 8 GB of memory. Each boot starts from the unchanged image. It covers pairing,
capture through shared memory, input, cursor, layouts, scaling, clipboard, sound, lock, login start,
firewall and package installation, with software encoding and decoding.

**CI:** build, clippy and tests on Linux with the Linux modules on, plus a package build.

### GPU test list

What needs the real card, written so an agent can run it on the machine alone. It becomes
one script, `tools/linux-gpu-check.sh`, that prints a single report.

1. Driver, kernel module, Hyprland version, and the encoder and decoder capabilities, including
   HEVC 4:4:4.
2. Capture into dmabuf: formats and modifiers offered, import into Vulkan, no black or torn frames
   in 1,000 captures.
3. Encode at 3840×2160, 60 and 120 fps: time per frame at p50 and p95 for NVENC through FFmpeg,
   and for Vulkan Video.
4. Decode the same streams at the same sizes, with frames staying on the GPU.
5. Host and viewer on the same machine: glass-to-glass with the block-code pattern.
6. HDR on: the captured picture's colours against known patches, SDR in and SDR out.
7. 150% scale: pointer position exact at the corners and centre, one video pixel per screen pixel.
8. Explicit sync in the viewer: no flicker or stale frames in 10 minutes, and memory use flat
   (there is an [open report](https://forums.developer.nvidia.com/t/host-memory-leak-in-wayland-explicit-sync-present-path-eglgears-wayland-repro-rtx-5080-610-43-02/371770)
   of a leak in driver 610).
9. Sleep and wake, display off and on, during a session.
10. Hardware cursor on: with the cursor painted into the picture, does moving only the cursor
    produce new pictures? Is there ever more or less than one cursor in the viewer?
    Does the viewer get the right shapes, also with HDR on, and how long after a change?

AMD and Intel need their own run of 1 to 5 on any machine with such a GPU, before Glide claims
support for them.

## Shared code with the Windows host

`host/session.rs` is one streaming session for every platform: the sender thread, pacing, keyframe
requests, retries, the receive loop, and taking control away when a session ends or crashes. A
platform supplies its capture and encoder (`Pipeline`), its input (`InputSink`), its cursor
(`CursorTask`) and what its screen shows (`Platform::screen`): `host/win/session.rs` and
`host/linux/mod.rs`. Host features added later (sound, clipboard, displays) put their
platform-neutral half in `host/` too, so both platforms get them.
