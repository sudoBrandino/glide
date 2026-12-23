# Design: Glide for Linux

Status: **proposed**. Nothing here is built yet. Facts marked ✔ were read in the source or package
data of the named version on 2026-12-23, and the Hyprland protocols were also seen on a running
Omarchy 4.6.2; facts marked ◻ still need a check on a real NVIDIA card
([GPU test list](#gpu-test-list)).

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
4. Files, display picker, sharp mode, UDP in the host. Then GNOME and KDE.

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

**Viewer, picture.** A Wayland window (smithay-client-toolkit) with a Vulkan renderer. Decoded
frames stay on the GPU. `presentation-time` gives the real time each frame reached the screen, and
tearing control is available for the lowest latency. The session is drawn into a surface it is
given, so the app UI from the toolkit decision can wrap it later.

**Scaling.** The host sends physical pixels: 3840×2160 at 150% is a 3840×2160 picture with
`scale` 1.5. The viewer uses `fractional-scale-v1` and `viewporter`, so one video pixel is one
screen pixel.

**Keyboard.** The protocol carries key positions (USB HID), not characters. The host sends them
with the desktop's current layout, so the layout in use on the Linux computer applies, as on the
other platforms. The viewer sends positions, and asks for `keyboard-shortcuts-inhibit` while it has
captured the keyboard: Super+1 then reaches the remote computer instead of switching workspaces.
The user can always release the capture with Glide's own shortcut.

**Sound.** PipeWire directly, for the default output's monitor (host) and playback (viewer).

**Idle and lock.** The viewer holds an idle inhibitor while a session is visible. On the host,
input from the viewer counts as activity. When the session is locked, the lock screen is what gets
captured and controlled, so a remote user can unlock it with the password.

**Theme.** Omarchy keeps the current theme's colours in
`~/.local/state/omarchy/current/theme/colors.toml` ✔. The app UI can read accent,
background and foreground from it. That waits for the toolkit decision.

## Security

The same rules as on the other platforms:

- Off by default: no listening socket until the user turns it on.
- Noise pairing with the 6-digit code on both screens, and pinned keys.
- Keys and settings in `~/.config/glide`, folder 0700, files 0600. A file with wider permissions or
  another owner is refused.
- No root service and no setuid program. Capture and input are the compositor's own protocols, as
  the logged-in user.
- Start at login is a systemd **user** service tied to the graphical session. Enabling it is the
  same switch.

**Firewall.** Omarchy blocks incoming connections ✔, so the port has to be opened once. That needs
the administrator password. The package installs a `ufw` profile but never opens anything itself.
Turning on the host shows the exact command, limited to private networks and Tailscale.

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

**Now, with no change to the handshake:** the Linux host listens on **7422** by default
(Mac 7420, Windows 7421). Each system then has its own pin on the Mac. The user pairs once with
each, and neither pairing disturbs the other. Over Tailscale the two systems are separate devices
with separate names anyway.

**On the Mac, so it also reads well:**

- The saved computer gets the platform "Linux", and a typed address without a port tries 7421
  and 7422.
- When one system of a saved PC doesn't answer but the other port does, say: "*Gaming PC* is
  running a different system (Linux). Connect to it, or pair once if you haven't."
- For two systems on the same port (a user changed it), an unknown key gets a calmer first
  sentence, "This is a different system from the one you paired," with both fingerprints and a
  **Pair as another system** button.

**What must not change:** a different key never connects by itself and never replaces a pin. The
viewer still stops before it reveals its own key. The second system is accepted only through a full
pairing, with the code compared on both screens. An impostor at the same address can therefore
trigger the message, but not the pairing.

The new default port and any change to §2.3 (several pins per address) are edits to `PROTOCOL.md`
and go to review first. The Mac changes are a separate pull request.

## Licenses

Glide's code stays MIT, and no GPL or AGPL code is copied. New crates are MIT, Apache-2.0, BSD or
WTFPL.

FFmpeg needs care. Glide links to the system's copy and doesn't ship it in the Arch package. Arch
builds FFmpeg with GPL parts ✔. MIT code may link to that, and Glide's own source stays MIT. A
portable tarball can't rely on the system's FFmpeg version (Arch has 9.1, Ubuntu 26.04 has 8.0 ✔),
so it would carry an LGPL build without x264 and x265.

## Packages

1. **Arch:** a `PKGBUILD` in `packaging/arch/`, and a built package with checksum on each GitHub
   release.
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

AMD and Intel need their own run of 1 to 5 on any machine with such a GPU, before Glide claims
support for them.

## Shared code with the Windows host

`host/win/session.rs` holds logic that isn't about Windows: the sender thread, pacing, keyframe
requests and the receive loop. Two copies would drift. The Linux work therefore starts with one
small mechanical pull request that moves these into `host/`, behind small traits for capture,
encoder and input. Host features added meanwhile (sound, clipboard, displays) should put their
platform-neutral half in `host/`, so Linux gets them too.
