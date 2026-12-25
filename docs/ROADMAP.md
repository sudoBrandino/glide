# Roadmap

## Feature status

| Feature | Status |
|---|---|
| Protocol + reference crypto vectors (Python, Swift, Rust all agree) | done |
| HEVC 4:2:0 low-latency / 4:4:4 "sharp" / H.264 fallback | done |
| **Hybrid mode**: 4:2:0 while moving, 4:4:4 at rest, pixel-diff patch rects, color-matched layers | done |
| Latest-frame-wins scheduling, network backpressure, idle quality refresh | done |
| Keyboard (USB HID usages, Ctrl→Cmd remap, Win/Alt-Tab capture), mouse, wheel, cursor shapes | done |
| Viewer: borderless fullscreen, auto-reconnect, status overlay, dims last frame on disconnect | done |
| `ViewSize`: host re-captures to match the viewer's monitor (no resampling at 1:1) | done |
| Either side connects: both listen and dial once they know the other's address (one-way firewalls), auto-redial | done |
| One signed `Glide.app` (control other computers; allow this Mac to be controlled) + LaunchAgent (stable TCC grants), `host.json` config | done |
| Power management: no idle sleep while hosting, display kept awake during a session | done |
| Wake a sleeping computer; lock, sleep, sign out, restart and shut down from the viewer; privacy screen | done (needs checks on real hardware, §12) |
| CI: Swift build + selftest, Rust tests, Windows cross-build artifact, vector check | done |
| Clipboard sync (text + images, both directions) | done |
| Audio (SCK system audio → PCM → WASAPI, jitter buffer) | done (§3.2) |
| File transfer, both directions (drag & drop, Finder copy + Ctrl+Alt+Shift+V, menu) | done (§6) |
| Finder copy → Ctrl+V in Explorer (contents sent on paste) | done (§6.7) |
| Multiple Mac displays: display picker (viewer menu, Ctrl+Alt+Shift+←/→, Mac menu bar), hot-plug fallback, remembered choice | done (§3.5) |
| Native input: smooth touchpad scrolling, relative mouse for games/3D, lock-key sync, media keys | done (§3.6) |
| Game controllers, touch and pen as what they are (controllers not yet on a Mac being controlled) | built, not yet tried with real devices (§3.10, §11, [design](design/CONTROLLERS.md)) |
| Viewer UX | in progress |
| Host UX: menu-bar item, automatic display mode, auth-gated session replacement | done |
| Security v2: Noise XX, key pinning, pairing with a code confirmed on both screens | done (PROTOCOL.md §1–2) |
| Virtual display matching the viewer (pixels and refresh rate) on a headless Mac (or beside your monitors, opt-in); physical displays never mirrored | done (needs a live-session check on real hardware) |
| Video over encrypted UDP on direct connections, falling back to TCP | done in 0.9 (§9; forward error correction later) |
| From anywhere through a small server of your own ([meet/](../meet/README.md)), which introduces the computers and relays where they can't connect directly | built, not yet tried between real home networks. No public server |
| Any computer to any other: Mac, Windows and Linux, each as host and viewer | built; [which pairs were tried](../README.md#what-works-today) |
| Computers that wait to be paired show up in the same network | built, not yet tried between two real computers |
| Every display at once, each in its own window | built, not yet tried with several real monitors |
| Administrator prompts and sign-in screens of a Windows PC | in progress ([design](design/SECURE_DESKTOP.md)) |
| iPhone and iPad app | in testing |

## Security v2 (done)

The v1 password handshake leaked a value an active impostor could test password guesses against
offline (security review, 2026-11-06). v2 replaces it (PROTOCOL.md §1–2):

- Noise_XX_25519_ChaChaPoly_SHA256 between long-term keys (Mac: `host-key` file; PC: DPAPI).
- Key pinning both ways; pairing confirmed with a 6-digit code on both screens (host commitment +
  nonces against code grinding); menu-bar alert or `glide-host --pair`/`--pair-code` headless.
- Version negotiation (`GLD2`), clear errors across v1/v2, per-address rate limiting, wall-clock
  pre-auth deadlines.
- A PAKE was rejected: CryptoKit has no raw curve operations.

Possible follow-ups: move the host key into the Keychain once the app has a provisioning profile
(data-protection keychain); show the pairing code on the Mac via a notification as well.

## v0 — LAN prototype (done)

- [x] Protocol spec plus reference vectors (Python), reproduced by Swift and Rust
- [x] Mac host:
  - ScreenCaptureKit capture
  - VideoToolbox HEVC/H.264 (4:2:0 low-latency, 4:4:4)
  - latest-frame-wins scheduling, backpressure, idle refresh re-encodes
  - CGEvent input, cursor shapes
- [x] Mac probe client: VideoToolbox decode, exact loopback latency, PNG dump, listen mode
- [x] Windows viewer:
  - Media Foundation hardware decode, D3D11 flip-model rendering
  - raw input with a low-level keyboard hook, Ctrl→Cmd remap
  - native cursor, borderless fullscreen
  - `--probe` and `--bench`
- [x] First real Windows → Mac sessions over the LAN

## v1 — daily-driver quality

Done:

- [x] **Dial-out mode:** `glide-host --connect` with auto-redial, and `glide-client --listen`.
  This is for networks that only allow host → viewer connections, such as a locked-down network segment.
- [x] **Hybrid sharpness:**
  - 4:2:0 low-latency while the screen moves, a standalone 4:4:4 IDR once it settles.
  - The viewer runs a second decoder, and both layers feed an RGB canvas.
  - Pixel-diff (`TileDiff`) patch rects, applied through scissor rects.
  - A post-sharp patch so the canvas never regresses.
  - Color-matched layers: BT.709 tagging, so there are no seams between patches and sharp pixels.
  - Encode takes about 10–12 ms at 2560×1440 and about 18 ms at 4K.
- [x] **App bundle and LaunchAgent:**
  - The signed `Glide.app` (`Glide Host.app` up to 0.7) keeps its privacy (TCC) grants across rebuilds.
  - `tools/make-host-app.sh` and `tools/install-host.sh` build and install it.
  - `--request-permissions`.
  - `host.json` stores the connect target (`--set-connect`) and, since security v2, the paired
    viewers.
- [x] **Power management:** no idle system sleep while hosting, no display sleep during a session,
  display wake on input, and capture retries while the display is asleep or locked.
- [x] **ViewSize:**
  - The viewer reports its current monitor's physical size and updates it when it changes.
  - The host re-captures to match, with no resampling at 1:1.
  - Display-mode changes on the Mac trigger a re-capture.
- [x] **Viewer auto-reconnect:**
  - The window survives disconnects and shows a status overlay over the dimmed last frame.
  - It releases held keys, then retries or re-listens.
  - Fullscreen is kept across reconnects.
- [x] **Clipboard sync:** text + images (PNG) both directions with loop/echo suppression
  (PROTOCOL.md §5).
- [x] **Audio:** ScreenCaptureKit system audio on the base capture stream → PCM s16le 48 kHz
  stereo → WASAPI through a drift-correcting jitter buffer (PROTOCOL.md §3.2). Mute with
  Ctrl+Alt+Shift+A.
- [x] **File transfer:** both directions (drag & drop, Finder copy + Ctrl+Alt+Shift+V, menu),
  sanitized names, no overwrite, SHA-256 verify, quarantine / Mark-of-the-Web, low-priority
  chunks with an ack window (PROTOCOL.md §6).
- [x] **CI:** a GitHub Actions workflow that runs:
  - the Mac release build and selftest;
  - Rust tests on Linux and Windows;
  - the MinGW cross-build, uploaded as an artifact;
  - a `--probe` smoke test;
  - the vector regeneration check.

Merged feature branches:

- [x] Viewer UX (merged): config file, hotkeys, stats HUD, tray, window placement, listen-mode
  admission control, then the setup dialog, Connections and Settings windows
- [x] Host UX (merged): menu-bar status item, automatic display-mode policy (crisp 1x / Retina
  HiDPI to match the viewer, restore on disconnect), auth-gated session replacement, pending
  connections evict-oldest with a per-source limit

Next:

- [x] **Security v2** (see the top of this file)
- [ ] **Virtual display** that matches the viewer (CGVirtualDisplay), for example a 4K monitor →
  1920×1080 HiDPI at 120 Hz. This drops the BetterDisplay dependency and the need to switch modes
  with `tools/display-mode.swift`. It is merged and on by default for a headless Mac (opt-in
  beside your monitors); physical displays are never mirrored
  ([DISPLAY_MANAGEMENT.md](DISPLAY_MANAGEMENT.md), [VIRTUAL_DISPLAY.md](VIRTUAL_DISPLAY.md)). The
  self-test passes on real hardware (macOS 27.3). It still needs a live session (lid close and
  open, restore and reconnect) before it can be marked done.
- [ ] **A screen that fits the viewer on PCs and Hyprland**: built, with its own tests; still to be checked on a
  real PC. GNOME, KDE and a PC without a monitor follow ([design](design/FITTED_SCREEN.md))
- [x] **UDP video transport**, because TCP head-of-line blocking hurts on loss: NACK, pacing and rate
  control shipped in 0.9; FEC may follow. [Design](design/UDP_VIDEO.md), PROTOCOL.md §9
- [x] Multi-monitor support and a display picker (PROTOCOL.md §3.5), and every display at once, each in its own window
- [ ] Glass-to-glass latency measurement on the real LAN
- [x] Clipboard: delayed-render virtual files on Windows paste (Explorer Ctrl+V of Mac files, PROTOCOL.md §6.7)
- [x] Clipboard: paste PC files in Finder (macOS 15 or later)
- [ ] Clipboard: big clipboard images could reuse the chunked file path so
  they don't stall video
- [x] Send files and folders to the Mac from either the tray or the Glide menu
- [x] Windows Connections: multi-word search and a favorites filter
- [ ] File transfer: OLE `IDropTarget` (drop feedback, virtual files from Outlook/zip) and resume of
  interrupted transfers
- [x] Audio: Opus (codec 2) for slow or distant connections, chosen by itself (PROTOCOL.md §3.2)
- [x] Microphone of the viewer for programs on a Linux host (PROTOCOL.md §14)
- [ ] Microphone on Mac and Windows hosts: an audio server plug-in, a signed driver ([design/MICROPHONE.md](design/MICROPHONE.md))

## v2 — beyond the LAN

- [x] **Tailscale-native support** on both platforms, with LAN fallback and no hard dependency
  ([TAILSCALE.md](TAILSCALE.md))
- [x] **Glide Cloud managed mode:** SSO, policies, audit and relayed sessions without open ports
  ([ENTERPRISE.md](ENTERPRISE.md))
- [x] **Reverse direction (preview):** a Mac viewer controlling a Windows host
  ([WINDOWS_HOST.md](WINDOWS_HOST.md)); tested on one Mac and one PC
- [x] **From anywhere, with your own small server** ([meet/](../meet/README.md)): introduces paired computers, which then connect directly where the
  routers allow it ([design/AWAY.md](design/AWAY.md)). Not yet tried between real home networks
- [ ] **Security keys:** use a YubiKey plugged into the PC on the Mac (OTP works today; FIDO2, SSH/PIV and OpenPGP designs, blockers and plan in [SECURITY_KEYS.md](SECURITY_KEYS.md))
- [ ] **USB redirection:** a USB device plugged into the PC (first a YubiKey) appears on the Mac as a real USB device, through usbipd-win on the PC and a virtual host controller on the Mac; needs Apple's `com.apple.developer.usb.host-controller-interface` entitlement. Design, protocol (PROTOCOL.md §8) and plan in [USB_REDIRECTION.md](USB_REDIRECTION.md)

## Known issues

- VideoToolbox rejects `MaxFrameDelayCount` and `PrioritizeEncodingSpeedOverQuality` in
  low-latency mode. This is harmless and only logged.
- Only one host process can capture at a time. A second ScreenCaptureKit stream interrupts the
  first. Stop the LaunchAgent before you run a host from the shell.
- `swift build` with the default build backend fails on a Command Line Tools-only setup. Use
  `--build-system native` there. It works with Xcode, which is what CI uses.
