# Glide architecture

This document covers how frames and input move through the system, and why the pieces are
shaped the way they are. [`PROTOCOL.md`](PROTOCOL.md) is normative for anything on the wire —
message layouts, the handshake and the record layer — and this file doesn't repeat it.

```
capture ─► diff ─► encode ─► record layer ─► TCP ─► record layer ─► decode ─► canvas ─► present
 (SCK)   (TileDiff) (VT)    (ChaCha20-Poly1305)                     (MF/D3D11) (RGB10A2) (flip model)
```

## Overview

The drawing shows one of the pairs, a Mac used from a Windows PC. Every system has both halves, and any of them can
be at either end.

```
 Mac host (glide-host, Swift)                                Windows viewer (Glide.exe, Rust)
 ───────────────────────────────                              ──────────────────────────────────────
 ScreenCaptureKit ─┬─ 420v stream ─► TileDiff ─► VT HEVC 4:2:0 ─┐      ┌─► MF decoder #1 (base) ──┐
   (display)       │   (pixel diff → dirty rects, 16-px aligned)│      │                           ▼
                   └─ BGRA stream ─────────────► VT HEVC 4:4:4 ─┤      │                    RGB10A2 canvas ─► D3D11
                       (hybrid "sharp" layer, at rest)          │      │                    (scissored rect ▲  flip-model
 CursorMonitor ─► cursor shape / position ──────────────────────┤      ├─► MF decoder #2 (sharp)─┘   swap chain
                                                                ▼      │
                                          ChaCha20-Poly1305 records over :7420
                                          (Noise XX handshake, pinned keys)
                                                                ▲      │
 CGEvent injector ◄── keys (USB HID) / mouse / wheel ───────────┘      └── raw input, Ctrl→Cmd remap, ViewSize
```

```mermaid
flowchart LR
  subgraph Mac["Mac host"]
    SCK[ScreenCaptureKit] --> E420[VideoToolbox<br/>HEVC 4:2:0 LL]
    SCK --> D[TileDiff<br/>patch rects]
    SCK --> E444[VideoToolbox<br/>HEVC 4:4:4 sharp]
    CUR[Cursor monitor]
    INJ[CGEvent injector]
  end
  NET(["TCP and UDP :7420<br/>ChaCha20-Poly1305"])
  subgraph PC["Windows viewer"]
    DB[MF decoder base] --> C[RGB canvas]
    DS[MF decoder sharp] --> C
    C --> SW[D3D11 swap chain]
    IN[Raw input + remap]
  end
  E420 --> NET
  D --> NET
  E444 --> NET
  CUR --> NET
  NET --> DB
  NET --> DS
  IN --> NET
  NET --> INJ
```

Video travels over encrypted UDP on direct connections since 0.9 and falls back to TCP; everything
else uses TCP. See [Transport and security](#transport-and-security).

## Components

| Side | Module | Role |
|---|---|---|
| Host | `mac/Sources/GlideCore` | Byte codec, message types, Noise XX handshake (`Noise.swift`, `Crypto.swift`), records (`Channel.swift`), pairing logic and rate limiter (`Pairing.swift`), control socket, HID keymap. It is shared by `glide-host` (the Glide app), `glide-probe` and `glide-selftest`. |
| Host | `glide-host/Trust.swift`, `TrustCLI.swift` | Host key file, paired-viewer list, pairing window + code confirmation (menu-bar alert, `glide-host --pair` over the control socket). `PairingAnnouncement.swift` announces this Mac in the local network while the window is open. |
| Viewer | `GlideCore/Nearby.swift`, `Viewer/NearbyComputers.swift`, `windows/src/nearby.rs` | The computers that announce themselves so, in "Add a computer" (Linux: `glide connect` without an address). Only fills in the form. |
| Host | `glide-host/main.swift` | CLI and `host.json` config, permission checks, the listener or dialer, power assertions. |
| Host | `glide-host/Session.swift` | One viewer connection: authentication, message dispatch, starting capture with retries, re-capture on display-mode changes and `ViewSize`, stats. |
| Host | `glide-host/VideoLink.swift`, `SessionStreams.swift` | What sends one display's video (TCP or UDP, backpressure, limits), and the extra displays of a session with their share of the encoder and the network (PROTOCOL.md §13, [design/ALL_DISPLAYS.md](design/ALL_DISPLAYS.md)). |
| Host | `glide-host/VideoPipeline.swift` | ScreenCaptureKit streams, frame scheduling, change tracking, the hybrid sharp layer. |
| Host | `glide-host/TileDiff.swift` | Pixel diff between consecutive NV12 captures, which produces the dirty rects. |
| Host | `glide-host/Encoder.swift` | VideoToolbox compression sessions (HEVC 4:2:0 or 4:4:4, H.264). |
| Both (Mac) | `GlideCore/JitterBuffer.swift`, `HostSound.swift`, `ViewerSound.swift`, `SoundCodec.swift`, `OpusCodec.swift` | Sound (PROTOCOL.md §3.2) without the devices: how much waits, planned from the network's timing; the codec choice; Opus through AudioToolbox. `glide-host/AudioPipeline.swift` captures, `Viewer/SoundPlayer.swift` plays. |
| Both (Windows, Linux) | `windows/src/audio/`, `host/audio.rs` | The same in Rust, with `opus-pure`. `audio/sim.rs` and `SoundNetworkTests.swift` play the same made-up networks through both. |
| Both | `windows/src/{viewer,host}/microphone.rs`, `GlideCore/ViewerMicrophone.swift` | The viewer's microphone for programs on the host (PROTOCOL.md §14, [design/MICROPHONE.md](design/MICROPHONE.md)). |
| Host | `glide-host/CursorMonitor.swift`, `InputInjector.swift` | Cursor shape and position out, CGEvent injection in. |
| Host | `glide-host/Power.swift` | Sleep and display-sleep assertions, display wake on input. |
| Host | `glide-host/ActiveDisplay.swift`, `GlideCore/Displays.swift` | Which display is served (PROTOCOL.md §3.5): the session's selection by identity, else Glide's virtual display while it is online ("Automatic"), else the `--display` pin, else the main display; the display list (a monitor that mirrors the virtual display is not listed). A `--display` pin turns the virtual display's default off. Capture, input, display-mode policy and the menu resolve it on use. |
| Host | `GlideCore/VirtualDisplayPolicy.swift`, `glide-host/VirtualDisplay.swift`, `CGlideVirtualDisplay` | The virtual display Glide streams on a headless Mac (or beside the monitors, opt-in), sized to the viewer's pixels and refresh rate; physical displays are never mirrored ([DISPLAY_MANAGEMENT.md](DISPLAY_MANAGEMENT.md)). The pure, unit-tested parts are the mode plan, the 6K creation limits, the lifecycle (create, resume, standby, destroy; removed when a physical display comes back), the arrangement (extend or alone) and the read-back parser. The rest is the CGVirtualDisplay lifecycle: removal deferred while every display sleeps, mode read-back through `CGDisplayBounds` plus a child process, and ending any leftover mirror while restoring the monitor's mode. A runtime-lookup Objective-C shim wraps the private classes ([VIRTUAL_DISPLAY.md](VIRTUAL_DISPLAY.md)). |
| Viewer | `GlideCore/DropFolder.swift`, `Viewer/PromisedDrop.swift` | Dropped files that aren't on the Mac's disk (Mail, Photos, a web page): the program they come from writes them to a temporary folder, from which they are sent. |
| Host | `GlideCore/FileNames.swift`, `FileTransfer.swift`, `FileKept.swift` | File transfer (PROTOCOL.md §6): name sanitizer, receiver, sender, `FileTransferEngine`; transfers that wait for a lost connection to come back (§6.9). |
| Both | `GlideCore/FileClipHost.swift`, `KeptClips.swift`, `CopiedFilesGate.swift` | Files copied in Finder, for pasting on the other computer, whichever controls which (PROTOCOL.md §6.7, §6.8): announcement, listing on request, fetches; the lists that wait for a lost connection to come back, so that pastes go on (§6.9); and when a viewer may announce them. |
| Both | `windows/src/copied.rs`, `windows/src/viewer/copied.rs` | The same on Windows and Linux: for the host and the viewer; and the viewer's side of a session, with when it may announce them. |
| Both | `windows/src/paste.rs`, `windows/src/win/paste.rs`, `windows/src/win/paste_target.rs` | The other end, in the viewer and in the Windows host: the listing made safe and streams that fetch on read and go on after a lost connection (PROTOCOL.md §6.9), unit-tested; the OLE data object that offers them to Explorer, on a thread of its own; and whether the drive pasted to can store Mark of the Web. |
| Both | `windows/src/linux/promised.rs`, `windows/src/host/linux/clipboard.rs` | That end on Linux: a small read-only file system (FUSE, without a library) that fetches on read, and the clipboard's list of paths in it. |
| Both | `GlideCore/FilePaste.swift`, `PasteFolder.swift`, `NfsServer.swift`, `PasteMount.swift`, `KeptPastes.swift`, `glide-host/PasteHere.swift` | That end on the Mac: what `paste.rs` does; the files as a small read-only file system over NFS on a Unix socket; mounting it, and taking it away however Glide ends; where it stays between two sessions of the same viewer; and the pasteboard's paths in it. |
| Host | `glide-host/HostFiles.swift` | Per-session file transfer wiring (chunk pacing on `bytesInFlight`, Finder pasteboard pull), notifications. |
| Both | `GlideCore/Cloud/` | Managed mode ([ENTERPRISE.md](ENTERPRISE.md)), UI-free and checked by `glide-selftest`: `ManagedConfig` (preference domain `dev.brandino.glide`), `CloudTypes` (API bodies, hub and relay frames, settings, permissions), `CloudClient` (URLSession API, device authorization polling), `CloudWebSocket` + `HubClient` (hub with jittered 1–60 s backoff, `revoked`/401), `EnrollmentStore` (`cloud-host.json` / `cloud-viewer.json`, 0600), `RelayBridge` (relay socket + loopback pair with the peer-port check), `SessionGrants` (in-memory single-use grants, the host's auth decision, the viewer's `relay:` pin), `CloudPolicy` (org settings, LAN gate, permission enforcement, offer decisions), `AuditReporter`, and `CloudDevice` (enrollment → hub → cached settings → revocation). |
| Host | `glide-host/CloudHost.swift` | Managed host: offers and the approval prompt, grants, relay bridges adopted as dialed connections, `session_state`, org policy applied to the listener, dialer and pairing window. Permissions are enforced in `Session.swift`, `ClipboardSync.swift` and `HostFiles.swift`. |
| Viewer (Mac) | `glide-host/Viewer/CloudViewer.swift` | Managed viewer: sign-in window (device authorization grant), the organization's hosts in the Connections window, `CloudConnector` (session request, relay, in-memory host-key pin) used by `ViewerSession.swift`. |
| Both | `GlideCore/Tailscale.swift`, `windows/src/tailscale.rs` | Tailscale detection (`tailscale status --json` from a trusted path), peer lists, Tailscale-first dial candidates, `--tailscale-only` binding ([TAILSCALE.md](TAILSCALE.md)). |
| Viewer (Mac) | `glide-host/Viewer/` | The Mac viewer for a Windows host ([WINDOWS_HOST.md](WINDOWS_HOST.md)), in the same app and process as the host: the computer list, in-process session windows (several at once), VideoToolbox decode with the sharp layer, key capture and session shortcuts; `ViewerCLI.swift` keeps the `glide-viewer` command. |
| Both (Mac) | `GlideCore/OneApp.swift`, `glide-host/GlideApp.swift`, `Hosting.swift` | One app, one process ([design/ONE_APP.md](design/ONE_APP.md)): the *Allow this computer to be controlled* switch and its upgrade migration (`AllowControl`), launch mode, Dock/menu-bar presence (`AppPresence`), the session list, and the app delegate. `Hosting` starts and stops the server, the menu-bar item and the login item with the switch. |
| Viewer | `windows/src/{protocol,crypto,net}.rs` | Codec, crypto and TCP transport. These are platform independent and unit-tested on Linux, macOS and Windows. |
| Viewer | `windows/src/{hid,annexb,bench}.rs` | Scancode → HID table, Annex-B splitter, the headless benchmark. |
| Viewer | `windows/src/input.rs` | Key routing (hotkeys, forwarding, keys left to Windows), keypad navigation, media keys, scroll source and direction, relative-motion messages. |
| Viewer | `windows/src/files.rs`, `files/kept.rs`, `drops.rs`, `win/files.rs`, `win/drop.rs` | File transfer: platform-independent service, transfers, lists of copied files and, in a host, pastes that wait for a lost connection to come back (§6.9), Win32 drag & drop (also of files that another program first has to write to a temporary folder) / notifications. |
| Viewer | `windows/src/displays.rs` | Mac display picker logic (§3.5): identity matching, cycling, remembered display, toasts. |
| Both | `windows/src/streams.rs`, `host/session/streams.rs`, `host/share.rs`, `viewer/panes.rs`; `GlideCore/Streams.swift`, `ViewerPanes.swift` | Every display at once (§13): the messages, how the displays share what there is, and which windows a viewer has. |
| Viewer | `windows/src/win/*` | Windows only: D3D11 device, Media Foundation decoders, renderer, window and input, cursor, `--probe`. |
| Both (Windows) | `windows/src/cloud/` | Managed mode for the Windows viewer and host: managed config from the registry, WinHTTP API and WebSocket transport, enrollment (DPAPI), hub, relay bridge, grants, permissions, audit, sign-in. |
| Both (Windows, Linux) | `windows/src/away/` | From anywhere, through a meeting point ([AWAY_PROTOCOL.md](AWAY_PROTOCOL.md), [design](design/AWAY.md)): link and pair keys, calls to the server, and the tunnel (`tunnel.rs`, `flow.rs`, without sockets or a clock, tested in a simulated network; `carrier.rs` has the sockets). A session runs over it unchanged. |
| Server | `meet/` | `glide-meet`, the meeting point: its own crate and lock file, one binary ([README](../meet/README.md)). |
| Host (Windows) | `windows/src/host/`, `src/bin/glide-host.rs` | `glide-host.exe` ([WINDOWS_HOST.md](WINDOWS_HOST.md)): trust store and pairing window, host side of the handshake with pre-auth limits, DXGI capture, Media Foundation encode, SendInput. |

## Host video pipeline

### Capture

- **Base stream.** `VideoPipeline` opens a ScreenCaptureKit stream of the chosen display:
  - It is scaled to the encoded size. That size is the display's native pixel width, capped at
    `--max-width` (default 3840) and at the viewer's reported width, and rounded down to even.
  - It runs at the target fps, with `showsCursor = false` because the cursor is sent separately.
  - It delivers `420v` (NV12, BT.709) frames, or BGRA in sharp mode.
- **Sharp layer (hybrid mode only).** The host requests a BGRA screenshot of the same display
  on demand for the 4:4:4 encoder.

Capture runs on a single serial `glide.video` queue. The first complete sample always supplies
a full picture. On subsequent complete samples, missing, empty, malformed or overly
fragmented regions fall back to the whole picture. The newest sample
replaces any older capture still waiting for the encoder. In hybrid mode the host starts a
pixel comparison in parallel with encoding.

### Scheduling and backpressure

- **Frames in flight:** the host keeps up to two frames in flight in the encoder
  (`GLIDE_INFLIGHT` overrides this). VideoToolbox pipelines them, so at 4K a new frame no longer
  waits for the previous one to finish: capture → encoded p50 went from 31.7 to 23.2 ms and the
  encoder keeps up with 60 fps ([LATENCY.md](LATENCY.md#capture-size-frames-in-flight-and-frame-rate)).
  An earlier measurement of +10–20 ms with two in flight was with low-latency rate control,
  which still behaves that way. After a lost frame, deltas already submitted behind it are
  dropped until the keyframe it asked for comes out.
- **Network:** `canSend` holds new encodes while the link is backed up: a video record the
  network stack hasn't taken for 50 ms, or more bytes on their way (send queue, channel and the
  socket's unacknowledged bytes) than 100 ms at the link's measured drain rate (at least
  128 KiB). Skipped captures aren't queued, so latency stays bounded and the next frame sent is
  the newest one. Encoded frames wait in the session's `VideoSendQueue` until the channel takes
  them; a base keyframe or a capture restart drops the stale ones still waiting there, and a
  viewer's keyframe request is ignored while a keyframe is already on its way.
- **Capture size and rate (fast and hybrid modes):** when the encoder skips more than 15% of the
  frames during sustained motion for 2 s, the capture steps down: first to 60 fps at the same
  width (above 60 fps), then the width (2560, then 1920), until the screen has been still for
  5 s; each time it falls behind again within a minute of a lift, the next lift waits longer
  (20 s, then 60 s). Sharp mode keeps the native size and rate.
  `GLIDE_ADAPTIVE_WIDTH=0` turns it off.
- **UDP video path ([PROTOCOL.md §9](PROTOCOL.md#9-udp-video-transport-v110)):** for a direct viewer with caps
  bit 19 the host offers an encrypted UDP path after the other caps. `Server` keeps one UDP socket
  per local address a session arrived on (bound at the TCP port, else ephemeral), demuxing
  datagrams by `conn_id`. `SessionUdp` wraps one path (its own `conn_id`, keys and pacer timer)
  around GlideCore's `UdpVideoSender`, a pure state machine with injected time that handles
  probing, fragmentation, NACK retransmission, tail probes, the token-bucket pacer and the
  loss/delay rate controller. Once the path is up, `Session` sends the configs and `VideoPath(1)`
  on TCP and routes `VideoFrame`s to the pacer; `canSend` then watches the pacer's backlog instead
  of the TCP checks, and the controller's bitrate goes to the live encoder. On a §9.7 trigger the
  video goes back to TCP and a new path is offered after 10, 30 and 90 s. The Rust hosts do the same
  with `windows/src/udp/{sender,rate}.rs` (the state machine), `udp/host.rs` (its socket and thread)
  and `host/udp.rs` (the session's side).
- **Display changes:** a display reconfiguration re-captures only if the captured display, its
  mode or the capture size changed (`GLIDE_RECAPTURE_ALWAYS=1` restores the old behavior).
- **Idle frames:** the host sends nothing while the screen is idle. In fast mode, an idle timer
  re-encodes the last frame a few times as **refresh** frames (flag bit1), so the rate controller
  can spend spare bits sharpening static text. Viewers exclude these frames from latency stats.

### Diff: from SCK dirty rects to patch rects

SCK's dirty rects are coarse. Electron and Chromium apps report the whole window as dirty for a
one-line change. In hybrid mode, `TileDiff` compares the new NV12 capture with the previous one:

- It compares both the Y and CbCr planes.
- It works in 64×32 tiles and only looks inside SCK's dirty regions.
- It returns merged rects of tiles that actually changed.

The diff takes a few ms at 4K. It runs *while* the hardware encoder works on the same frame, and
at most two comparisons can be in flight. Only one encoded picture can wait for a comparison.
After 25 ms or when the next encode completes, the host uses the original capture bounds and
ignores the late result.

Before sending, the rects go through `VideoPipeline.takeRects`:

- They are padded for codec bleed, aligned to 16 encoded pixels so that 4:2:0 chroma never
  straddles a rect edge, merged and clamped.
- If the rects cover enough of the frame that a full update is cheaper, the frame goes out without
  rects.
- A frame with an empty rect list means "decode, but the canvas is unchanged".

### Encode

`Encoder.swift` wraps VideoToolbox compression sessions:

- **Base layer:** HEVC 4:2:0 with normal rate control by default (low-latency rate control is
  opt-in with `GLIDE_LL=1`; [LATENCY.md](LATENCY.md)), no B-frames, and parameter sets in-band
  with every keyframe. H.264 is used when the viewer lacks HEVC. In sharp mode the base
  layer is HEVC 4:4:4.
- **Bitrate:** automatic by default, about 0.2 bits per pixel per frame (0.25 for 4:4:4), capped
  at 250 Mbps. `--bitrate-kbps` and `SetMode` override it.
- **Sharp layer:** a separate HEVC 4:4:4 session. It encodes only standalone IDRs, so it is
  configured at 5 fps with a generous per-frame bitrate budget, so that a still screen is crisp.

Typical timings on an M3 Pro:

- Base-layer encode: about 10–12 ms at 2560×1440 and about 18 ms at 4K.
- A 4K 4:4:4 IDR occupies the encoder for about 25–40 ms.

### Hybrid mode (host side)

The state machine in `VideoPipeline` works as follows:

1. **Changes go out as base-layer frames.** While the screen changes, every change is sent on the
   4:2:0 base layer with patch rects.
2. **Classifying changes.** A *significant* change (a large area) restarts the "sharpen" countdown.
   A small change, such as a blinking caret, a clock or a spinner, doesn't restart it. Instead its
   area is added up since the last sharp frame.
3. **When to sharpen.** Once the base stream has caught up, `HybridRefinement` schedules an
   on-demand screenshot for one standalone 4:4:4 IDR (flag bit2).
   - A significant change or a full base update starts a 200 ms countdown (`GLIDE_SHARP_DELAY_MS`).
   - Small changes totaling over 3% of the screen need one quiet second and 3 s since the
     last attempt. Smaller edits need two quiet seconds and 10 s since the last attempt.
     Identical captures leave the quiet timer alone.
4. **Resumed motion.** The host checks for a new significant change, a full base update or a
   backed-up link before submitting the screenshot to VideoToolbox and again before sending
   the encoded picture. If any applies, it skips that picture and schedules another attempt.
5. **Patch after the sharp frame.** Small changes can go out on the base layer while the
   screenshot or encode runs. The host patches them back on top of the sharp picture so the
   viewer ends up showing the latest content.

**Color-matched layers.** Base pixels come from SCK's 420v output and sharp pixels from BGRA.
Base-layer patches sit right next to sharp pixels on the canvas, so the two must convert
identically:

- SCK tags BGRA buffers as sRGB, which made VideoToolbox also convert the transfer curve. Dark
  grays then landed about one code value off the base layer, which showed up as faint squares
  around patches.
- The sharp buffers are re-tagged as BT.709 so VT applies only the matrix. Both layers then decode
  to the same RGB on the viewer.

**Windows and Linux hosts.** `windows/src/host/sharp.rs` makes the same decisions there, without
anything platform-specific: it turns changed areas into rects, keeps them with their picture while it
is in the encoder, and says when a sharp picture is due. `host/session.rs` asks the platform's
`Pipeline` for it (`sharpen`, `sharpened`). On Windows, Media Foundation encodes the base
layer and NVENC the sharp one (`host/win/nvenc.rs`); one shader converts for both (`host/win/yuv.rs`).

### Cursor, input and power

- **Cursor:** the cursor is never part of the video. `CursorMonitor` sends `CursorShape` (BGRA
  bitmap, scaled to encoded pixels, cached by id so repeats are `CursorShapeRef`) and `CursorPos`.
  The viewer shows it as the native Windows cursor, so pointer movement has zero video latency.
- **Input:** input arrives as USB HID usages and normalized mouse coordinates. `InputInjector`
  posts CGEvents on a dedicated queue; its pure logic (pointer mapping, click counting, scroll
  conversion) is in `GlideCore/InputLogic.swift` and checked by `glide-selftest`. Remapping such as
  Ctrl→Cmd happens on the viewer, so the host injects exactly what it receives.
  - Pointer: `x·width` over the captured display's bounds in points, with the delta fields set.
  - Scrolling: notched wheels become line scrolls; touchpads and high-resolution wheels become pixel
    scrolls inside a gesture (began/changed/ended, ended after 100 ms idle). PROTOCOL.md §3.6.
    `GLIDE_SCROLL_LINES` (default 3 per notch) and `GLIDE_SCROLL_PIXELS` (default 48 per notch) tune it.
  - Keys: media keys are posted as system-defined events. On an ISO keyboard type the HID 0x35/0x64
    keys are swapped like macOS's own driver does; `GLIDE_KEYBOARD_TYPE=ansi|iso|jis` overrides the
    Mac's keyboard type for injected keys.
- **Power:**
  - While the host runs, it holds a *prevent idle system sleep* assertion, because a sleeping Mac
    can't dial out or answer.
  - During an authenticated session, it holds *prevent display sleep*, since there is nothing to
    capture with the display off.
  - Mouse and keyboard input declare user activity, which wakes the display.
- **Capture failures:** capture start retries every 2 s while the display is asleep, locked or
  reconfiguring, and the session stays up meanwhile. Display-mode changes such as a HiDPI switch
  trigger a debounced re-capture with a new `VideoConfig`.
- **Which display:** the one `ActiveDisplay` resolves at each capture start, never a cached ID.
  A viewer (`SelectDisplay`) or the Mac's menu bar can select another display for the session; the
  same re-capture path then moves video and input to it, and `DisplayModeController` restores the
  old display's mode and applies its policy to the new one. When the selected display goes away
  the next re-capture falls back to the default display, and returns when it comes back
  (`DisplayChanged` tells the viewer why).

### Connection management

- **Listening:** `Server` always runs an `NWListener` (unless `listen: false` with a PC address).
- **Dialing** (`--connect`, `connect` in `host.json`, or the setup window): it also keeps one
  outbound `NWConnection` to the PC and redials 2 s after it drops. The dialer stays idle while a
  session that came in through the listener is active, so there is one session at a time. The
  viewer mirrors this (`windows/src/viewer/session.rs`, `both_round`): with the Mac's address it takes a
  queued inbound connection first, else dials for 1.5 s, else waits 2 s for the Mac to dial in.
  Whichever direction the network allows connects.
- Either way, the connection is handed to a new `Session`, and there is only one active session.
  A connection must authenticate before it can replace the active session, and a managed (Glide
  Cloud) session is never replaced: a LAN viewer is answered AuthResult 5 (busy) meanwhile.

## Viewer

### Threads

The viewer (`windows/src/win/app.rs`; the session is in `windows/src/viewer/session.rs`, which has
nothing of Windows in it) runs these threads:

- **UI thread:** the Win32 window and message loop, raw keyboard and mouse input, a low-level
  keyboard hook that sends Win, Alt+Tab and similar keys to the host, the cursor, fullscreen,
  and monitor and DPI tracking. It never writes to the socket itself: input goes through a queue
  to the **input thread**, so a full socket (a file upload) can't stall the keyboard hook.
- **Render thread:** owns the D3D11 device, both Media Foundation decoders, the canvas and the
  swap chain. Frames arrive from the network over a channel and are presented as soon as they
  decode.
- **Session thread:** dials a saved address by default. On Windows it can also listen while
  dialing (reverse connect or a positional address, `both_round`) or listen alone. It runs one
  connection at a time and survives disconnects. While disconnected it shows a status line over
  the dimmed last frame, releases held keys and listens or dials again. Dial-only viewers back off
  from 1 to 30 s on network failures.
  The session thread also checks for unanswered pings, even if the receive thread still sees video.
  Each connection has its own receive thread and a 2 Hz ping thread from `net.rs`. The receiver
  tracks RTT and the host clock offset using the lowest-RTT samples of a sliding 30 s window,
  with drift tracking (LATENCY.md).

### Decode

`win/decoder.rs` drives the Media Foundation decoder MFTs:

- HEVC comes from the HEVC Video Extension. H.264 is built in.
- `win/decoders.rs` tries both with the embedded clips and remembers the result in `decoders.json` until
  Windows, a driver, the extension or Glide changes. The viewer claims only what worked, so the host
  picks a codec this PC decodes. If a clip fails twice although the driver says that the card can do it,
  the result counts only for this start: Glide tries again while nobody is connected, or at its next start.
- `decoding.rs` decides what comes next when a decoder fails during a session: once more, then the
  processor (H.264), `fast` mode (the sharp layer), or a new connection that asks for H.264. Failures on
  a lost graphics device, or in the first ten seconds after it came back or the PC woke up, don't count.
  The next session the person starts tries the better codec again; after two failures in a row it rests for a day.
  So does a codec that was being decoded when the graphics device was lost three times within two minutes.
- Decoding runs in hardware through D3D11 (`MFT_MESSAGE_SET_D3D_MANAGER`) in low-latency mode,
  or on the processor, whose pictures are uploaded into textures. Then the viewer asks for at most
  1920 pixels in width and 60 fps, and `pace.rs` lowers that if the processor falls behind.
- Output formats are NV12 or P010 for 4:2:0, and AYUV, Y410 or Y416 for 4:4:4.

Decoded frames are copied into the viewer's own shader-readable texture.

At startup, the viewer decodes small clips embedded in the exe (`windows/assets/`) to find out
what the GPU can really do. It advertises HEVC 4:4:4 (`codec_caps` bit1, which enables hybrid
mode) only if the 4:4:4 clip actually decodes.

### Canvas model (hybrid mode, viewer side)

The Windows renderer can present a full frame directly from its decoded texture. When it needs
to combine patches, dim the picture or read pixels for a latency test, it first copies the
latest frame into a **canvas**, an RGB10A2 texture the size of the encoded video.

- **Base-layer frames** go to decoder #1 and are always decoded, in order.
  - A non-keyframe with patch rects is converted (BT.709 limited → RGB) into the canvas through
    **scissor rects**, so only the changed rectangles are written. Pixels outside them keep
    whatever they had, which may be sharper 4:4:4 content.
  - Any other base frame replaces the whole canvas.
- **Sharp-layer frames** go to decoder #2, a separate, independent decoder with AYUV output.
  Each one is a standalone IDR that replaces the whole canvas.
- **`VideoConfig`** resets the base decoder and the canvas and invalidates the sharp layer. A new
  `SharpLayerConfig` follows it in hybrid mode.

Resizing or exposing the window re-presents the last picture without waiting for a new frame.
The picture is drawn aspect-fit into a waitable flip-model swap chain (maximum frame
latency 1). The desktop viewers center the picture at native size or a whole multiple when
that fills at least 15/16 of the limiting dimension. Bars on the other axis don't count.
Wayland also needs to be able to express that placement in logical units. Windows uses the
same filter for direct frames and the canvas. When enlarging, it blends only where an output
pixel straddles a source pixel boundary, so whole multiples repeat the original pixels.

### The Mac viewer's picture

`Viewer/PictureDecoder.swift` does the same with VideoToolbox and Metal, and adds nothing to the way
of the fast layer:

- **Two decoders** run side by side. `CanvasOrder` (`GlideCore/Canvas.swift`, plain logic with tests)
  decides what is shown when their pictures come out in another order than the frames went in. A change
  never waits for the sharp picture before it; when that one comes, the change goes on top again.
- **Whole pictures of either layer go to the screen as decoded**, 4:2:0 or 4:4:4, without a copy. As long
  as no sharp pixels are shown, that includes base frames with patch rects.
- **Only a patch on a sharp picture is put together** (`SharpCanvas`), into a new 4:4:4 picture. It stays
  in the video's Y'CbCr: brightness is copied, color is spread from 4:2:0 in whole numbers. There
  is no conversion to RGB that could differ between the layers; macOS converts every picture the same
  way, by the same color tags (`PictureColor`).
- **A small patch costs next to nothing** (a few letters being typed): while sharp pixels are on screen a second
  copy of the picture is kept ready, and the processor writes just the changed part into it (`SoftPatch`).
  Larger patches, and ones that come before the copy is ready, are made by the graphics card.
- **Hybrid mode is asked for only if this Mac can show it:** its hardware decoder has to turn a small 4:4:4
  clip into the right pixels first (`SharpSupport`). A sharp picture that fails to decode costs a
  keyframe; after three in a row the viewer asks for fast mode, and the session goes on.
- **A decoder that falls behind ends nothing** (`GlideCore/VideoBacklog.swift`, one for each layer). The queue that
  hands it pictures also reads the network. While the decoder is only slow, that queue waits as soon as 8 pictures do,
  which slows the host down. If the decoder has finished nothing for 0.25 s, the queue goes on: 30 pictures wait at
  most, further ones are left out, and a keyframe is asked for once the decoder has caught up. Time in which the
  viewer itself stood still doesn't count as the host's silence either (`SilenceClock`).
- **On whole pixels:** `PointerMath.videoRect` applies the same placement rule in backing pixels.
  The display layer fills that rectangle exactly, and pointer events use the same rectangle.

### View size

- **At connect:** ClientHello reports the window's client area in physical pixels (a maximized or
  fullscreen window: about the monitor's size), capped by the viewer's Stream resolution setting.
- **On changes:** a new window size (resize, maximize, another monitor, a DPI or display change)
  sends `ViewSize` once it has been stable for 400 ms, never during a resize drag, because the Mac
  host rebuilds its virtual display for each new size.
- **Host response:** the host re-captures so the encoded width is at most the view width, and
  never sends more pixels than the viewer can show 1:1. This is why the Mac's display mode should
  match the viewer monitor (see the [user guide](USER_GUIDE.md#troubleshooting)).

### Latency instrumentation

Every frame is timestamped at each stage on both sides: SCK PTS, capture callback, encoder
submit and output, enqueue, and send completion on the host, carried in a `FrameTiming` message
(PROTOCOL.md §3.4). On the viewer: receive, decode, canvas update, `Present()`, and the vblank
from DXGI frame statistics. `latency::Tracker` joins the two by frame id, using the
sliding-window min-RTT clock sync. The HUD shows p50s, the viewer reports them back to the host
log and menu bar, and a block-code test pattern provides ground truth. See
[LATENCY.md](LATENCY.md).

## Transport and security

The session uses TCP with `TCP_NODELAY`. Each record is a 4-byte length plus ChaCha20-Poly1305
ciphertext, with per-direction keys and counters. The details are in PROTOCOL.md §1–2.

- **Writes:** the viewer shares one encrypted writer across threads, which keeps a single send
  counter.
- **Backpressure:** the host tracks bytes in flight per connection for backpressure.

On direct connections both viewers can receive video over encrypted UDP
([PROTOCOL.md §9](PROTOCOL.md#9-udp-video-transport-v110)). TCP carries the offer, per-direction
keys, path changes and video configs. Only video frames, probes and feedback move to UDP.
The receiver (`windows/src/udp/`, and `UdpVideoReceiver.swift` on the Mac) rejects replays, reassembles frames in order, requests missing
fragments and reports lost base frames in feedback.
Both paths feed the same video handler. If UDP fails, the host switches video back to TCP.

**Security v2:** a Noise_XX_25519_ChaChaPoly_SHA256 handshake between long-term keys, key pinning
on both sides, and a one-time pairing confirmed by a 6-digit code on both screens (with a host
commitment so a man in the middle can't grind matching codes). The host decides after msg3:
paired key → session, pair request in an open window → pairing, otherwise AuthResult and a
rate-limit strike. A session is "authenticated" for `SessionRegistry` only once a paired viewer's
ClientHello arrives, so pairing and rejected attempts never touch the active session. Details and
rationale: PROTOCOL.md §1–2.

## File transfer

File transfer (PROTOCOL.md §6) shares the session's connection with video and input, so it is
built to only use spare capacity:

- **Host → viewer.** `FileTransferEngine` runs on its own utility queue. It sends a chunk only
  while the connection's `bytesInFlight` (video backlog) is below 256 KiB and at most 512 KiB is
  unacknowledged; it re-checks when a chunk leaves the send queue and every 3 ms while blocked. So
  a keyframe never queues behind more than ~512 KiB of file data.
- **Viewer → host.** The viewer's `net::Sender` is shared by input, control and chunks.
  `send()` (input/control) registers itself before taking the lock; `send_bulk()` (chunks) only
  starts a record while no normal send is waiting. An input event therefore waits for at most
  the one chunk already being written (≤ 256 KiB); the ack window bounds what sits in socket
  buffers. A unit test (`net::tests::input_never_waits_behind_more_than_one_chunk`) checks this.
- **Receivers** write on their own thread/queue (never the receive path), ack each chunk after
  writing it, verify SHA-256 before renaming, and refuse peers that ignore the window.
- The viewer's `files::Service` and the host's `FileTransferEngine` are the same state machine
  (one outgoing + one incoming transfer, offer → answer → chunks/ends → done, cancel either way).

## Testing

- **Reference vectors:** three hand-written Noise implementations (Swift, Rust, Python
  `tools/glide_noise.py`) all run the official Noise vectors (`docs/noise-vectors.json`).
  `tools/gen_vectors.py` writes the Python reference transcripts (`docs/test-vectors.json`), the
  Rust tests write `docs/test-vectors-rust.json`; Swift replays both as host and viewer, Rust
  replays the Python one, Python (`--check`) replays the Rust one. CI regenerates and compares.
- **Host protocol without capture:** `GLIDE_HOST_TEST_MODE=1 glide-host --port N` with a scratch
  `GLIDE_HOST_CONFIG_DIR` runs handshake, pairing and the control socket but never captures,
  injects input or changes the display — for testing against the real viewer next to a live host.
- **End-to-end on the Mac:** `glide-probe` is a Mac-side client that uses VideoToolbox decode. It
  measures exact capture → decoded latency on loopback, can animate a test window, and dumps PNGs.
  `tools/compare.swift` builds per-tile error heatmaps from a Mac screenshot and a viewer frame dump.
- **File transfer:** `docs/file-transfer-vectors.json` (messages + adversarial names) is checked by
  all three implementations; `glide-selftest` runs the receiver/sender and an engine loopback;
  `cargo test` runs a two-service loopback; `glide-selftest --file-host PORT` is a capture-free
  host (real `SecureChannel` + `FileTransferEngine`) for end-to-end tests with the real viewer;
  `mock_host.py --file-*` covers the viewer, including adversarial offers.
- **Viewer without a Mac:** `tools/mock_host.py` plus `tools/make_streams.sh` exercise the viewer:
  - mode switches and decoder resets;
  - hybrid sharp IDRs followed by rect-limited base frames.
