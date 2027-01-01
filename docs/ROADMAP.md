# Roadmap

## Feature status

As of Glide 1.1.1, a checked box means the feature is implemented. Some still need live testing.
See [What works today](../README.md#what-works-today) for the combinations tried.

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
| Wake a sleeping computer; lock, sleep, sign out, restart and shut down from the viewer; privacy screen | built, real hardware checks pending (§12) |
| CI: Swift build + selftest, Rust tests, Windows cross-build artifact, vector check | done |
| Clipboard sync (text + images, both directions) | done |
| Audio (SCK system audio → PCM → WASAPI, jitter buffer) | done (§3.2) |
| File transfer, both directions (drag & drop, Finder copy + Ctrl+Alt+Shift+V, menu) | done (§6) |
| Finder copy → Ctrl+V in Explorer (contents sent on paste) | done (§6.7) |
| Multiple Mac displays: display picker (viewer menu, Ctrl+Alt+Shift+←/→, Mac menu bar), hot-plug fallback, remembered choice | done (§3.5) |
| Native input: smooth touchpad scrolling, relative mouse for games/3D, lock-key sync, media keys | done (§3.6) |
| Game controllers, touch and pen as what they are (controllers not yet on a Mac being controlled) | built, not yet tried with real devices (§3.10, §11, [design](design/CONTROLLERS.md)) |
| Viewer UX: setup, Connections, Settings, hotkeys and stats | done |
| Host UX: menu-bar item, automatic display mode, auth-gated session replacement | done |
| Security v2: Noise XX, key pinning, pairing with a code confirmed on both screens | done (PROTOCOL.md §1–2) |
| Key exchange against later decryption by a quantum computer: sessions between two updated computers combine X25519 with ML-KEM-768 | built, not released yet. Pairing and identity keys still use X25519 ([what it protects](THREAT_MODEL.md#session-handshake-revisions)) |
| [Mac virtual display](VIRTUAL_DISPLAY.md) sized to the viewer | built, hardware self-test passed on macOS 27.3. Live session checks remain |
| Video over encrypted UDP on direct connections, falling back to TCP | done in 0.9 (§9; forward error correction later) |
| From anywhere through a small server of your own ([meet/](../meet/README.md)), which introduces the computers and relays where they can't connect directly | built, not yet tried between real home networks. No public server |
| Mac, Windows and Linux as hosts and viewers | built, [Linux is a preview](LINUX_HOST.md) |
| Computers that wait to be paired show up in the same network | built, not yet tried between two real computers |
| Every display at once, each in its own window | built, not yet tried with several real monitors |
| [Secure Screens](WINDOWS_HOST.md#secure-screens) from a packaged Mac viewer over a direct connection | shipped in 1.1.1 with the all-users Windows MSI. Unlocking a signed-in session and answering administrator prompts are separate opt-ins. After restart or sign-out, sign in locally first |
| [iPhone and iPad viewer](../ios/README.md) | in testing |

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
  - Signing `Glide.app` with a stable identity preserves its privacy (TCC) grants across rebuilds.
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
- [x] Host UX (merged): menu-bar status item, display mode controls (Automatic leaves physical
  displays unchanged), auth-gated session replacement, pending
  connections evict-oldest with a per-source limit

Features and outstanding checks:

- [x] **Security v2** (see the top of this file)
- [x] **Mac virtual display** matching the viewer's size and refresh rate. On by default when
  headless, opt-in alongside physical displays. Glide never mirrors them.
  [Display settings](DISPLAY_MANAGEMENT.md) · [Hardware self-test](VIRTUAL_DISPLAY.md#self-test)
- [ ] Check a live Mac session through lid close and reopen, display restoration and reconnect.
- [x] **A screen that fits the viewer** on [Windows](WINDOWS_HOST.md#a-screen-that-fits-yours)
  and [Hyprland](LINUX_HOST.md#a-screen-that-fits-yours). Windows needs a monitor or a dummy plug.
  Hyprland can create a screen without one. GNOME and KDE lack automatic fitting.
- [ ] Check screen fitting on real PCs ([design](design/FITTED_SCREEN.md)).
- [x] **UDP video transport**, because TCP head-of-line blocking hurts on loss: NACK, pacing and rate
  control shipped in 0.9; FEC may follow. [Design](design/UDP_VIDEO.md), PROTOCOL.md §9
- [x] Display picker (PROTOCOL.md §3.5) and every display at once, each in its own window.
  Still to check with several real monitors.
- [ ] Glass-to-glass latency measurement on the real LAN
- [x] Clipboard: delayed-render virtual files on Windows paste (Explorer Ctrl+V of Mac files, PROTOCOL.md §6.7)
- [x] Clipboard: paste PC files in Finder (macOS 15 or later)
- [ ] Clipboard: big clipboard images could reuse the chunked file path so
  they don't stall video
- [x] Send files and folders to the Mac from either the tray or the Glide menu
- [x] Windows Connections: multi-word search and a favorites filter
- [x] [File transfer](USER_GUIDE.md#file-transfer) on Windows accepts drops from Outlook and open ZIP files.
- [x] Transfers can resume after a lost connection when both ends support it (PROTOCOL.md §6.9).
- [x] Audio: Opus (codec 2) for slow or distant connections, chosen by itself (PROTOCOL.md §3.2)
- [x] Microphone of the viewer for programs on a Linux host (PROTOCOL.md §14). Still to check on real computers.
- [ ] Microphone on Mac and Windows hosts: an audio server plug-in, a signed driver ([design/MICROPHONE.md](design/MICROPHONE.md))

## v2 — beyond the LAN

- [x] **Tailscale-native support** on both platforms, with LAN fallback and no hard dependency
  ([TAILSCALE.md](TAILSCALE.md))
- [x] **Glide Cloud managed mode:** SSO, policies, audit and relayed sessions without open ports
  ([ENTERPRISE.md](ENTERPRISE.md))
- [x] **Mac viewer controlling a Windows host** ([WINDOWS_HOST.md](WINDOWS_HOST.md)).
  Ordinary desktop sessions were tried on one Mac and one PC.
- [x] **From anywhere, with your own small server** ([meet/](../meet/README.md)): introduces paired computers, which then connect directly where the
  routers allow it ([design/AWAY.md](design/AWAY.md)). Not yet tried between real home networks
- [x] [SSH agent forwarding](SECURITY_KEYS.md#using-ssh-agent-forwarding) from a Windows PC to a Mac is experimental and off by default.
- [ ] [Security keys](SECURITY_KEYS.md) for FIDO2, PIV and OpenPGP remain under study. OTP uses keyboard input and still needs a hardware check.
- [ ] [USB redirection](USB_REDIRECTION.md) remains disabled. The Mac virtual controller needs Apple's USB host controller entitlement and real-device testing.

## Known issues

- VideoToolbox rejects `MaxFrameDelayCount` and `PrioritizeEncodingSpeedOverQuality` in
  low-latency mode. This is harmless and only logged.
- Only one host process can capture at a time. A second ScreenCaptureKit stream interrupts the
  first. Stop the LaunchAgent before you run a host from the shell.
- `swift build` can fail with only the Command Line Tools. Use `--build-system native` for the
  Swift package. [Packaging Glide.app](BUILDING.md#mac-app) requires Xcode.
