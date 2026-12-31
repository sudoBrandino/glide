# Glide for Windows (`Glide.exe`)

One Windows app, `Glide.exe`, with three roles (`../docs/design/ONE_APP.md`):

- **The app** (no options): the computer list, one tray icon, Settings → This computer. One per
  Windows user; starting it again brings the open window forward.
- **A session** (`--session ID`, started by the app on Connect): the Rust viewer for one saved
  computer, in a window of its own. It decodes HEVC/H.264 with Media Foundation on the GPU
  through D3D11, renders through a flip-model swap chain, and forwards keyboard and mouse input.
- **The host agent** (`--host-agent`, headless): lets another computer control this PC
  (`../docs/WINDOWS_HOST.md`). The app runs it while "Allow this computer to be controlled" is on.

The wire protocol is defined in `../docs/PROTOCOL.md`. `glide-client.exe` and `glide-host.exe`,
0.7's two programs, ship for one more release as small forwarders that start `Glide.exe` with the
matching role (see *Run*).

## Layout

| path | what |
|---|---|
| `src/protocol.rs`, `src/crypto.rs` | Message codec and the ChaCha20-Poly1305 record layer. Works on any OS. |
| `src/noise.rs`, `src/handshake.rs`, `src/identity.rs` | Security v2: Noise XX (checked against the official vectors in `../docs/noise-vectors.json`), the Glide preambles/payloads/pairing commitment/SAS (against `../docs/test-vectors.json` and the Rust-generated `../docs/test-vectors-rust.json`), and the viewer's key (`identity.dpapi`). |
| `src/net.rs` | TCP (NODELAY), shared encrypted writer, receive thread, 2 Hz ping, RTT and clock offset. Includes `--listen` reverse mode. |
| `src/audio.rs` | Audio jitter buffer (priming, drift-correcting resample, underrun/overflow handling). Platform independent, unit-tested. |
| `src/hid.rs` | Set-1 scancode → USB HID usage table, plus the Ctrl↔Cmd / Win↔Control remap. Unit-tested. |
| `src/config.rs`, `src/hotkeys.rs`, `src/hud.rs` | Config file (load/save/migration, CLI-vs-config precedence, per-monitor window placement), hotkey table, stats-HUD text. Pure Rust, unit-tested. |
| `src/clipboard.rs` | Clipboard sync logic without Win32: CRLF↔LF, echo guard, DIB↔PNG (`png` crate). Unit-tested. |
| `src/files.rs` | File transfer (PROTOCOL.md §6) without Win32: name sanitizer, receiver (temp → SHA-256 → no-overwrite rename), sender (folder walk, chunking), `Service` (transfers + ack window). Unit-tested, incl. a two-service loopback. |
| `src/held_picture.rs` | How long the last picture stays up while the video restarts within a connection, and when it dims. Unit-tested. |
| `src/session_log.rs` | What `viewer.log` says about a session: a line of numbers about once a minute, a summary at the end and why it ended. Unit-tested. |
| `src/annexb.rs`, `src/bench.rs` | Annex-B access-unit splitting, and the headless benchmark driver. |
| `src/settings.rs` | The Settings window's model, platform independent: settings read from the config, validation of the typed fields, which changes apply at once and which need a restart, writing only the changed fields back. Unit-tested. |
| `src/cloud/` | Managed mode (Glide Cloud, `../docs/ENTERPRISE.md`): policy, API types, WinHTTP transport, enrollment, hub, relay bridge, session grants, permissions, audit, sign-in. See *Managed mode* below. |
| `src/app_args.rs`, `src/dispatch.rs`, `src/forwarder.rs`, `src/bin/` | `Glide.exe`'s command line and roles (app, `--session`, `--viewer`, `--host-agent`, `--usb-setup`), what a second launch hands to the running app, and what the forwarders `glide-client.exe` / `glide-host.exe` run. Unit-tested. |
| `src/ipc.rs`, `src/supervisor.rs`, `src/app_migrate.rs` | The app's per-user pipe messages (JSON, validated), the host agent's restart backoff (1 s doubling to 60 s), and the update from 0.7 (switch state, sign-in entries, shortcuts). Platform independent, unit-tested. |
| `src/setup.rs` | Setup logic, platform independent: install folder, Mac address check and port test, this PC's address. |
| `src/reverse.rs` | Reverse connect in the app, platform independent and unit-tested: which saved computers it answers for, when it listens, which computer a Mac dialing in is, whether to ask or open (and how often to ask), the one-time review of 0.7's default, and the socket hand-off line. |
| `src/firewall.rs` | Windows Firewall decisions, platform independent and unit-tested: which rules let the Mac in or block it, which 0.7 rules are left over, and exactly which rules a repair may change. `src/win/firewall.rs` reads and writes the rules through the `INetFwPolicy2` COM API (no PowerShell). |
| `src/tailscale.rs` | Tailscale detection, peer discovery, Tailscale-first dial resolution, `--tailscale-only` binding, and Connections-window peer rows (zero hard dependency). Unit-tested. |
| `src/paste.rs` | Files copied on the Mac, for Ctrl+V in Explorer (PROTOCOL.md §6.7) without Win32: listing, file group descriptor, `Reader` (fetches on read, holds the end back until the SHA-256 matches), cancel and progress. Unit-tested against a fake Mac; `src/paste_mock_tests.rs` runs it against `tools/mock_host.py` (`cargo test --lib paste_mock -- --ignored`). |
| `src/linux/promised.rs` | The same files on Linux: a small read-only file system (FUSE), whose files fetch their contents when a program reads them. Unit-tested with a fake kernel; `cargo test --lib promised -- --ignored` mounts it and copies with `cp`. |
| `src/drops.rs` | Dropped files that aren't on the disk, without Win32: a program's list of them, and the temporary folder they are sent from. Unit-tested. |
| `src/copied.rs`, `src/viewer/copied.rs` | Files copied here that the controlled computer may paste (PROTOCOL.md §6.8) without Win32: what is announced and withdrawn, which paste may read what, and the viewer's switches (sharing, keyboard, lock). Unit-tested; the host uses the first one for §6.7. |
| `src/win/` | Windows only: `d3d` (device + DXGI device manager), `decoder` (MF decoder MFT), `render` (shaders, swap chain, text panels), `app` (window, input, cursor, fullscreen, hotkeys, the session loop incl. both mode), `clipboard` (clipboard listener/apply), `files` (what is dropped, notifications, open folder), `drop` (the drop target, and files that another program hands over), `paste` (the OLE data object with files copied on the Mac), `audio` (WASAPI output), `cursor`, `probe`, `bench_decoder`, `dpapi` (identity key encryption), `prompt` (questions and messages: pairing codes, requests, errors), `settings` (Settings window), `setup` (shortcut and registry helpers), `placement` (monitors), `tray` (a `--viewer` window's tray icon), `glide_app` (the app: single instance, tray, migration, agent supervision, sessions), `reverse` (the app's reverse-connect listener and the socket hand-off to a session), `pipe` (`\\.\pipe\glide-<SID>`: current user only, no remote clients), `session_link` (a session's link to the app), `connections` (the computer list; the app's main window), `this_computer` (Settings → This computer). |
| `src/host/`, `src/host_main.rs` | **The host agent** (`Glide.exe --host-agent`), the Windows host (a Mac controls this PC, see below). Platform independent and unit-tested: `trust` (host.json, pairing window, host key), `auth` (host side of the handshake, pairing, rate limiting; tested end to end against the viewer's `net::Connection`), `stream` (validated viewer messages), `input` (HID → scancode, wheel, absolute mouse), `video` (sizes, codec, bitrate, Annex-B, cursor bitmaps), `hdr` (HDR desktop → SDR: SDR white level, capture format, tone-mapping math). Windows only, `src/host/win/`: `capture` (DXGI Desktop Duplication), `tonemap` (GPU tone mapping of HDR desktops), `convert` (D3D11 video processor, BGRA → NV12), `encoder` (Media Foundation H.264/HEVC MFT), `inject` (SendInput), `cursor`, `agent_link` (status and pairing prompts to the app over the pipe), `session`. |
| `res/`, `build.rs` | Icon, manifest (themed controls, PerMonitorV2) and version info, linked into the exe: MinGW `windres` for the GNU target, `rc.exe` (via `embed-resource`) for MSVC. Regenerate the icon with `../tools/make_icon.py`. |
| `assets/` | Small clips embedded in the exe for `--probe`. Regenerate them with `../tools/make_streams.sh --clips-only`. |

## Build (on macOS, cross-compiling)

```sh
export PATH="$HOME/.cargo/bin:$PATH"                          # rustup; rust-toolchain.toml picks the version
cargo test                                                    # native unit tests, including the test vectors
cargo build --release --target x86_64-pc-windows-gnu          # needs x86_64-w64-mingw32-gcc (Homebrew mingw-w64)
scp target/x86_64-pc-windows-gnu/release/Glide.exe <pc>:glide/Glide.exe      # plus glide-client.exe / glide-host.exe for old shortcuts
```

`.cargo/config.toml` sets the MinGW linker and `+crt-static`. The exes need only system DLLs.
Shaders are compiled at runtime with `D3DCompile` from `d3dcompiler_47.dll`, which ships with Windows.

## Run

```
Glide.exe [--background] [--this-computer] [--pair]     (the app)
Glide.exe --session ID [viewer options]                 (one saved computer; the app starts this on Connect)
Glide.exe --viewer [viewer options]                     (0.7's glide-client.exe command line)
Glide.exe --host-agent [host options]                   (0.7's glide-host.exe command line; see below)
Glide.exe --version | --help
```

- No options: open Glide, its computer list. `--this-computer` opens Settings → This computer;
  `--pair` opens it with the pairing window. `--background` is what the sign-in
  entry passes: Glide starts in the notification area without a window, unless **Open Glide when
  I sign in** is on.
- The viewer options (after `--viewer`, or after `--session ID`):

```
Glide.exe --viewer <host[:port]> [--no-listen] [--mode fast|sharp|hybrid] [--no-ctrl-as-cmd] [--no-clipboard] [--clipboard-sync-secrets] [--no-audio] [--bench SECONDS] [--probe]
Glide.exe --viewer --listen [PORT] [same options]
Glide.exe --viewer --connection NAME [same options]                  (use a saved connection; it becomes the default)
Glide.exe --viewer --list-connections                                (print the saved connections)
Glide.exe --viewer --tailscale [host[:port]]                         (list the computers found on Tailscale, or force Tailscale-first for host)
Glide.exe --viewer --no-tailscale <host[:port]>                      (disable Tailscale-first resolution for this run)
Glide.exe --viewer --forget-host [host[:port] | --listen [PORT]]     (unpair, then exit)
Glide.exe --viewer --identity                                        (print this viewer's key fingerprint)
Glide.exe --viewer --firewall-status                                 (what Windows Firewall says about Glide.exe and the listen port)
```

- **Forwarders.** `glide-client.exe ARGS` runs `Glide.exe --viewer ARGS`, and `glide-host.exe
  ARGS` runs `Glide.exe --host-agent ARGS`: both wait for it and pass its output and exit code on.
  A plain launch opens the app instead: `glide-client.exe` (or with `--startup`, 0.7's sign-in
  entry: `--background`), `glide-host.exe` with no options (0.7's Startup shortcut: the app in the
  background), `glide-host.exe --setup` (This computer) and `glide-host.exe --pair` (its pairing window).
  They will be removed in a later release.

`Glide.exe` is a Windows GUI program: started from Explorer, the Start menu, a shortcut or at sign-in, no
console window appears, and messages go to `%LOCALAPPDATA%\Glide\app.log` (the app), `viewer.log` (sessions
and `--viewer`), `host.log` (the host agent) and `update.log` (the update helper), each moved to `.log.1`
past 2 MB. [Troubleshooting](../docs/USER_GUIDE.md#troubleshooting) explains how to match a process in
`app.log` to a session or host failure. Started from a terminal,
it attaches to it: the printing options (`--help`, `--version`, `--identity`, `--list-connections`,
`--probe`, …) and the log print there, and output redirected to a file or pipe stays redirected. The terminal
doesn't wait for a GUI program, so its prompt comes back first; `start /wait Glide.exe …` (cmd) or
`Start-Process -Wait -NoNewWindow Glide.exe …` (PowerShell) waits (the forwarders wait by themselves). Ctrl+C
at that prompt doesn't close Glide.

### The Glide app

Double-click `Glide.exe` or open **Glide** from the Start menu. One copy runs per Windows user: a
second launch only brings the open window forward (it hands its options to the running app over
the per-user pipe `\\.\pipe\glide-<SID>`, which only this user's processes can open, and never
from another computer).

- **The Glide window** lists your computers: the saved ones and those Tailscale sees, with
  Connect, Add, Edit, Duplicate, Remove and Unpair, and at the bottom left **This computer**, **Settings** and
  whether this PC can be controlled (which opens **This computer**). Connect (or a
  double-click) opens that computer in its own session window (`Glide.exe --session ID`); a
  computer whose session is already open is marked "(open)", and Connect brings its window
  forward. Closing the Glide window keeps Glide in the notification area.
- **The tray icon** (one, the app's): Open Glide, up to 10 saved computers (favorites first, then
  the most recently used; a check marks the open ones), your organization's computers (managed),
  **Allow this computer to be controlled**, Pair a computer…, the running managed session with
  **End the managed session**, This computer…, the version, Quit Glide (closes everything;
  it asks once, and only while something is connected).
- **This computer** (`--this-computer`, a place in Settings): the switch **Allow this computer to be controlled** (off
  on a new install; the `AllowControl` policy can force it and grey it out), the host agent's
  status and where it listens, the paired computers with **Unpair**, **Pair a computer** with a
  countdown, the Windows Firewall check with **Check again** and **Repair** (one
  administrator prompt, for Windows' own firewall object, so no Glide code runs elevated: it adds
  the **Glide** rule for TCP 7421, and **Glide (reverse connect)** for TCP 7420 while a saved computer uses reverse
  connect, and removes 0.7's rules for the programs in this folder).
- **The host agent.** While the switch is on, the app runs `Glide.exe --host-agent` (no window)
  and restarts it after a crash or if its first full status takes more than 60 s. Only a child
  started by this app has that deadline. The first retry waits 1 s, doubling each time up to 60 s.
  A minute of running after initialization resets the delay. Policy, elevation and unreadable settings
  or keys stop retries. The agent reports its status and sends pairing and managed-session
  prompts to the app, which shows them. Turning the switch off stops it. The agent exits by itself
  if the `AllowControl` policy turns control off.
- **Pairing prompts.** A Mac that wants to control this PC: the agent asks the app over the pipe,
  and the app shows the 6-digit dialog (and the managed-session approval) and sends the answer
  back. A Mac this PC connects to: its session window shows the dialog.
- Test hooks (`--features test-hooks` builds only): `GLIDE_CONNS_DUMP=x.bmp` (see *Saved
  connections*).

### Start at sign-in

One sign-in entry, the `HKCU\…\Run` value **Glide** = `"<folder>\Glide.exe" --background`. Glide
writes it while **Allow this computer to be controlled** or **Open Glide when I sign in** is on,
and removes it when both are off (the MSI's `AUTOSTART=1` / `HOSTAUTOSTART=1` write the same
entry for every user under `HKLM`). Started that way, Glide opens no window unless **Open Glide
when I sign in** is on, runs the host agent if the switch is on, and exits if neither needs it.

Updating from 0.7, the first start of `Glide.exe` turns the switch on if Glide Host started at
sign-in (its Startup shortcut "Glide Host.lnk", a Run value "Glide Host", or the MSI's
`HOSTAUTOSTART`) or had paired Macs, and **Open Glide when I sign in** on if the viewer started at
sign-in (Run value "Glide Viewer", or the MSI's `AUTOSTART`). It keeps the old sign-in entries until
it saves the choices and updates the new entry. It removes the Start menu's
"Glide Viewer", "Glide Host" and "Glide Host - Pair New Mac" shortcuts, when they point into this
folder, and adds one Start menu entry, **Glide** (not for an MSI installation, which has its
own). Settings, keys, ports and pairings stay as they are.

### Saved connections

Glide remembers the Macs it connects to; each session window shows one of them.

- **The Glide window** (in a session: Glide menu → *Computers…*): the saved Macs, grouped, with
  their pairing state and when each was last used. Connect, add, edit, duplicate, remove and unpair
  from there.
- **Reverse connect** is a per-computer option, **Let the other computer connect to this PC** in
  Add/Edit (`accept_incoming`): the Mac can connect to this PC on `listen_port` (7420). While a
  paired computer has it on and Glide runs (window or tray icon), the app listens there; when the
  Mac dials in, it admits the address (`allowed_peers`, back-off) and picks the computer (the only
  one, else by its address). **A call opens nothing by itself:** the app checks the Mac's key
  against the computer's pin and hangs up before this PC's part of the handshake
  (`net::check_host_key`; the Mac learns nothing about this PC and redials later, backing off), then
  shows a notification, "*Studio* wants to connect". Clicking it within 30 s opens the computer's
  window, which connects as Connect does (it dials the Mac, or waits for its next call); a later
  click opens the Glide window. A computer is asked about at most once every 5 minutes, unless its
  window was opened since (`reverse::Calls`). A Mac with another key counts against its address
  and shows nothing. **Open automatically when this computer calls** (Add/Edit, under reverse
  connect; `open_when_called`, off by default) opens the window without asking instead: the app
  hands the socket to a new session process (`--session ID --incoming`, `win/reverse.rs`), which
  checks the Mac's pinned key before it opens a window. While that computer's window is open, the
  window listens itself (both mode). An unpaired computer pairs from its window (Connect).
  Reverse connect is off for computers you add. Glide 0.8.1 turns it off once for every saved
  computer with an address (config `reverse_connect_reviewed`, `reverse::review`): 0.7 had it on
  by default and its config can't tell that from a choice. A computer without an address only
  waits for its Mac and keeps it. It needs the **Glide (reverse connect)** firewall rule (This
  computer → Repair firewall…); if the port is taken, a notification says so.
- **Search** (Ctrl+F or Alt+S) matches all words on the same computer, in any order. Try `office 10.0`
  for a group and part of an address. Tailscale peers also match tailnet names, IPs and tags.
  Organization hosts match the organization name and tags. The count includes all visible results.
- **All groups**, beside the search, shows only the saved computers of one group, by its exact name. A search
  for the name also finds other computers. Search and favorites work within the group.
- **Favorite** (Alt+T) stars the selected saved connection without switching sessions. Use
  **Favorites only** (Alt+F) with or without a search. **Clear** (Alt+L) resets all three filters.
  These filters apply only while the window is open.
- **Tray**: up to 10 saved connections (favorites first, then the most recently used); a check
  marks the open ones. Pick one to connect.
- `--connection NAME` picks one by name, id or address and makes it the active one, so plain
  launches use it from then on. It can't be combined with a positional host or `--listen`. An
  unknown name exits with code 2 and lists the saved names.
- `--list-connections` prints them (`*` = active) with address, group and pairing state.
- Config: `connections` (list of `{ "id", "name", "platform": "mac", "address", "accept_incoming",
  "open_when_called", "group", "favorite", "last_connected" }`) and `active_connection` (an id). The active connection
  is mirrored into `host` / `accept_incoming`, which the connect path and pairing still use; a
  `host` written by install.ps1, by hand or by an older viewer is added to (or updates) the
  list when the config loads. A session started with a host on the command line doesn't change
  the list.
- Pairing is per connection. A Mac paired while this PC was only listening is pinned under
  `listen:PORT`; when its address is then entered (Set up, or an upgrade from an older viewer)
  that pin moves to the new connection, so other saved Macs don't inherit it.
- Test hook (`--features test-hooks` builds only): `GLIDE_CONNS_DUMP=x.bmp` saves a capture of the
  computer list after about 0.5 s and closes it.

### Settings window

Glide menu, system menu or tray → *Settings…*; in the Glide window, **Settings** at the bottom left.
The look and the places are `src/ui/settings.rs`, the model and its rules `src/settings.rs`, what
Windows has to do `src/win/settings.rs` and `src/win/this_computer.rs`.

A change is checked, saved and in use at once. Typed text counts on Enter, or when another field or
place gets the keyboard; Esc puts it back, and otherwise closes the window. Unpair, Remove, Reset and
Repair ask first. Ctrl+Tab and Ctrl+Page Down go to the next place, Ctrl+Shift+Tab and Ctrl+Page Up
back. Press F6 to move between the sidebar and the first setting on the page.

| Place | Settings (config key) |
|---|---|
| This computer (only in the app) | See *The Glide app* above |
| General | Open Glide when I sign in (`open_at_signin`; see *Start at sign-in*), Keep the connection bar in sight (`bar_pinned`), Show connection details (`hud`) |
| Picture and sound | Video bitrate (`bitrate_preset`, automatic by default), Picture quality (Automatic, Hybrid, Fast or Sharp in `mode`), Picture size (`stream_resolution`, absent, `"2560"` or `"1920"`), Play the other computer's sound here (`audio`), Start muted (`audio_muted`) |
| Keyboard and mouse | Ctrl works as Command on a Mac (`ctrl_as_cmd`), Natural scrolling (`natural_scrolling`) |
| Clipboard and files | Share the clipboard (`clipboard`), Also share what is marked as private (`clipboard_sync_secrets`), Share files (`file_transfer`), Accept files from the other computer (`file_receive`), the folder for received files (`download_dir`), Let a Mac use devices plugged into this PC (`usb_redirection`) |
| Advanced | Let the other computer connect to this PC (`accept_incoming` of the current connection), Port (`listen_port`), Allowed addresses (`allowed_peers`, one IP or CIDR per line), the largest transfer in GB and the most files in one (`file_max_total_bytes`, `file_max_files`), paired Macs (`pinned_hosts`) with Unpair, this PC's key, Remembered displays (`last_display`), Reset (keeps saved connections, pairings, allowed addresses and start at sign-in), the settings file (opens in Notepad) |

- **Validation:** the port (1–65535), the limits (0.01–16384 GB, 1–1,000,000 files), the folder
  (a full path, `%VARIABLE%\…` allowed, empty = `<Downloads>\Glide`) and each allowed address. A bad
  value is not saved; its place opens and shows the reason under the field.
- **If saving fails**, nothing of the change stays, in the file or in memory
  (`Store::update_or_undo`), and the window says so.
- **Applied at once** to the session the window belongs to: connection details, connection bar,
  picture quality and video bitrate, Ctrl→Command, natural scrolling, mute,
  clipboard sharing (it reconnects if the host is too old to switch it), private items, allowed
  addresses (checked on the next connection), forgotten displays. Changed in the app, a setting
  reaches windows that are open already when they connect again; the window says so.
- **After a restart** of the session: turning the Mac's sound on or off, the settings about files, the
  port, letting the Mac connect, and unpairing the Mac Glide is using. The window says so, and when it
  closes Glide offers to restart the session.
- Changing the port keeps a pairing made while the Mac connected to this PC (`pinned_hosts` /
  `last_display` under `listen:PORT` move to the new port). The Mac must then use that port too.
- Only the settings that changed are written, so a pin or an allowed address the running session
  adds while the window is open is kept.
- Test hook (`--features test-hooks` builds only): `GLIDE_SETTINGS_DUMP=x.bmp` prints the settings
  as text, saves a capture of every place (`x-1.bmp` …) and closes the window.

### Config file, identity and pairing

Settings live in `%APPDATA%\Glide\config.json` (set `GLIDE_CONFIG_DIR` to use another folder). The file
is created on first run and rewritten when settings change. Most of it is in the Settings window (see above); edit the rest by hand (Settings → Advanced → *Open config file…*).

```json
{
  "version": 1,
  "listen_port": 7420,      // where the Mac can connect to this PC (glide-host --connect)
  "host": null,             // "mac.local:7420" = dial the Mac
  "accept_incoming": false, // with "host": true also listens on listen_port
  "connections": [],        // saved connections (see Saved connections); the active one sets "host"
  "active_connection": null, // id of the saved connection in use ("c1"), or null
  "open_at_signin": false,  // "Open Glide when I sign in" (absent = decided on the first start of Glide.exe)
  "mode": null,             // "fast" | "hybrid" | "sharp"; null = auto (hybrid if 4:4:4 decodes)
  "bitrate_preset": "automatic", // also "low_latency" (6 Mbps), "balanced" (20), "high_detail" (60) per display
  "ctrl_as_cmd": true,       // Ctrl → Command, Win → Control (menu → Input)
  "natural_scrolling": false, // reverse the wheel/touchpad direction sent to the Mac (menu → Input)
  "hud": false,             // stats overlay, toggled with Ctrl+Alt+Shift+H
  "bar_pinned": false,      // connection bar always visible (menu → Pin connection bar)
  "audio": true,            // play the Mac's sound (false = --no-audio)
  "audio_muted": false,     // Ctrl+Alt+Shift+A
  "clipboard": true,        // clipboard sync with the host (false = --no-clipboard)
  "clipboard_sync_secrets": false, // also send clipboard items password managers mark private
  "security_keys": false,   // experimental: let sessions use this PC's SSH agent (PROTOCOL.md §7, SECURITY_KEYS.md)
  "allowed_peers": [],      // listen mode: IPs/CIDRs allowed to connect; [] = pin the first host's IP
  "pinned_hosts": {         // host keys pinned by pairing, per target ("host:port" or "listen:PORT")
                            // "port", "system": where an address without a port was found, and what runs there
    "listen:7420": { "key": "5714…0c36", "name": "Mac mini", "paired": "2026-11-06T13:05:09Z" }
  },
  "file_transfer": true,    // drag & drop to the Mac, Ctrl+Alt+Shift+V, pasting in Explorer, receiving (caps bits 11, 20)
  "file_receive": true,     // accept files the Mac sends, and files copied there
  "download_dir": null,     // null = <Downloads>\Glide; "%USERPROFILE%\..." variables are expanded
  "file_max_total_bytes": 8589934592,
  "file_max_files": 10000,
  "last_monitor": "\\.\DISPLAY1",
  "windows": { "\\.\DISPLAY1": { "x": 0, "y": 0, "w": 2400, "h": 1400, "maximized": false, "fullscreen": true, "mon_w": 3840, "mon_h": 2160 } },
  "last_display": {         // Mac display picked in the viewer, per target, by identity (PROTOCOL.md §3.5)
    "listen:7420": { "id": 5, "vendor": 4268, "model": 16999, "serial": 825380938, "name": "DELL U2723QE" }
  }
}
```

(The real file is plain JSON, without comments.)

The viewer backs up the original as `config.json.bad.*` before repairing invalid settings.
A malformed saved computer or pairing doesn't remove the others. Invalid entries in
`allowed_peers` match no address. Correct them in Settings before saving changes.

In the viewer and host configuration files, the limits are 16 TiB and 1,000,000 files.
Glide preserves an explicit zero in the file, though the Settings fields require positive values.
An oversized limit falls back to 8 GiB or 10,000 files without resetting the other limit.
To turn off transfers, use `"file_transfer": false` in the viewer or `"files": {"enabled": false}` in the host.

- **Precedence:** command-line flags win over the config file.
  - A positional `host` (both mode; `--no-listen` = dial only; `--listen PORT` sets the port it
    listens on), then `--listen [PORT]` alone (listen only), then the config's `host` (dial only
    unless `"accept_incoming": true`), then listening on `listen_port`. `--connection NAME`
    first makes that saved connection the config's `host`.
  - `--mode` wins over `"mode"`, which wins over auto.
  - `--no-ctrl-as-cmd` / `--ctrl-as-cmd` win over `"ctrl_as_cmd"`.
  - `--no-audio` wins over `"audio"`.
  - `--no-clipboard` wins over `"clipboard"`.
- **Identity and pairing (security v2, `docs/PROTOCOL.md` §1–2):** no password.
  - The viewer's key is `identity.dpapi` next to `config.json` (DPAPI, current user: only this Windows account on this PC can use it). It is created on first run; `--identity` prints its fingerprint.
  - First connection to a host: the Mac must be in pairing mode (Glide Host menu → *Pair New Viewer…*, or `glide-host --pair` on the Mac). A dialog shows a 6-digit code and both key fingerprints; click *The codes match* only if the Mac shows the same code, and confirm there too. The host key is then pinned in `pinned_hosts`.
  - The dialog names the address it is pairing with: the address dialed, or, when the Mac connected to this PC, the IP that connection came from. *Cancel* has the keyboard, and *The codes match* stays off until the window has been in front for a second (again each time it comes to the front), so a Return or Space typed just then can't confirm it. It doesn't take the keyboard from another app: its taskbar button flashes instead.
  - Not paired yet / Mac not in pairing mode: the window says so ("the Mac isn't accepting pairing — … Pair New Viewer…") and keeps retrying, so opening the pairing window on the Mac is enough. The Mac's handshake says whether its pairing window is open; while it is closed the viewer doesn't send a pair request at all.
  - **Inbound pairing window:** an unpaired viewer accepts a pairing started by a Mac that *connects to this PC* (reverse connect) only for 15 minutes after its session starts, after *Forget host*, or after *Allow the Mac to pair* (a `--viewer` window's tray). Outside it, such a connection is closed before the pairing prompt and the status line says how to allow it. This keeps first setup working on a network where only the Mac can connect (start the viewer, then open *Pair New Viewer…* on the Mac), without letting any host on the LAN raise the prompt at any time. One successful pairing closes the window. Pairing when this PC dials the Mac, and re-pairing a host whose key is already pinned, don't need it.
  - A different host key than the pinned one: "HOST KEY CHANGED …", and the viewer never reveals its own key to it. If the Mac was really reset: tray → *Forget host (unpair)…*, then pair again.
  - If the Mac removed this viewer, the next attempt asks to pair again (still requiring the pinned Mac key).
  - Pre-auth limits: until the host has proven its pairing commitment the 5 s pre-auth deadline applies (wall clock); the pairing dialog then has 120 s in total.
  - v1 leftovers: `password.dpapi` is left in place but not read (it is mentioned once in the log); `--password` and `GLIDE_PASSWORD` are ignored; a plaintext `"password"` key in `config.json` is removed. Older key names (`port`, `listen`, `connect`, `no_ctrl_as_cmd`) are still migrated.
- **Window:** the window placement is remembered per monitor: the position, the size, and whether it is maximized or fullscreen.
  - At startup the window reopens on the last monitor it was on, in the same state.
  - If that monitor is gone, it uses the saved state of the monitor under the cursor, or opens centered.
  - A saved rect that no longer fits (for example after a resolution change) is clamped into the monitor's work area.
- **Listen-mode admission control** (defense in depth; see `src/peers.rs`):
  - **Allowlist:** if `allowed_peers` is non-empty, connections from any other IP are closed right after `accept()`, before a single handshake byte is sent or read. Entries are IPs or CIDRs, for example `"192.168.1.50"` or `"192.168.1.0/24"`. Refused connections are shown in the status line, not only in the log.
  - **Trust on first use:** if `allowed_peers` is empty, the IP of the first peer that completes an authenticated session is pinned there (logged, and shown in the "Connected" toast). Tray → *Forget host (unpair)…* clears it together with the pinned key.
  - **The Mac's address changes (DHCP):** while `allowed_peers` holds the single plain address that trust on first use wrote and a host key is pinned, a connection from another address still gets a handshake, but it must present the pinned host key before the viewer sends anything about itself (a different key is refused before msg3, and a new key can't pair this way). It is treated like an unpinned peer (global budget) and backs off harder (4 s, 32 s, then 60 s). When it authenticates, the pin moves to the new address ("the Mac's address changed to …" in the toast). To refuse every other address before the handshake regardless, write the entry as a CIDR (`"192.168.1.50/32"`) or list several entries.
  - **Backoff:** a failed handshake blocks the peer for 1 s, doubling on each further failure up to 60 s. Connections from a blocked peer are dropped without a handshake, and a successful session resets it. Peers are tracked per address; a whole IPv6 /64 is blocked for 60 s once 8 of its addresses fail within 10 minutes, so a peer can't escape by rotating addresses within its /64. A host named by a single-address `allowed_peers` entry (the pinned Mac) is tracked on its exact address only, so other devices in its /64 can never block it; nor can they block a host that completed a session in the last 24 hours, and link-local (fe80::) addresses are tracked per address only. Not counted as failures: the host's "unknown viewer", "pairing window closed" and "busy" answers, the viewer not asking to pair because a pairing window is closed, and a connection closed before the host sent anything (one the Mac gave up on while it waited in the listen backlog). So opening *Pair New Viewer…* on the Mac is never answered by a blocked redial.
  - **Global budget (unpinned only):** while nothing is pinned, more than 10 failed handshakes from all peers within 60 s refuse every unpinned peer for 60 s. Pinned or allowlisted hosts are never affected.
  - **Pre-auth timeout:** a peer that hasn't completed the handshake after 5 s is disconnected.

  These limit who may start a handshake; the host's pinned key is what authenticates it.
- **Tray icon:** a session window has none (the app's icon is the one; *Computers…* in
  the Glide menu opens the app). A `--viewer` window has its own:
  Connect / Disconnect / Reconnect, Stats overlay, Mute, Allow the Mac to pair (listening and not
  paired), Computers…, Open Glide, Set up control of this PC…, Settings…, Forget host (unpair)…, Quit.
  - *Disconnect* also stops listening, so the host can't reconnect until you choose *Connect*
    (or press Enter / click in the window).
  - Left-click brings the window to the front.


- **The viewer survives disconnects.** The window opens right away and shows a centered status line, for example
  "Waiting for host on port 7420…".
  - In `--listen` mode it goes back to listening after every disconnect. When only dialing, it retries a lost
    connection after 1 s and doubles the delay up to 30 s on repeated network failures. Reconnect skips the wait.
  - **Both mode** (a positional host or a saved address with `accept_incoming` on, unless overridden by `--no-listen`): one loop,
    one connection at a time. Each round it first takes a Mac connection that arrived while it was
    busy (it waits in the kernel backlog), else dials the Mac with a 1.5 s connect timeout, else waits
    up to 2 s for the Mac to dial in. Whichever direction the network allows connects; the status
    line says "Connecting to … (it can also connect to this PC)". If port 7420 is taken it
    dials only and says so. The pin is stored under the address (`host:port`) for both directions;
    a pin under `listen:PORT` (a viewer that used to listen) is used and copied to the address.
  - While disconnected, the last picture stays on screen, dimmed, under a status line such as "Connection lost — …" or "Not paired with … yet — …".
  - Held keys and buttons are released, and local keys stop being captured until the host is back.
  - A new connection resets the decoders and canvas through the normal VideoConfig/SharpLayerConfig flow.
  - Fullscreen is kept across reconnects.
  - Only closing the window exits.
- **View size:** ClientHello reports the window's client area in physical pixels, as the window
  opens (`src/view_size.rs`). A maximized or fullscreen window asks for about its monitor's size; with
  NVIDIA DSR that is the DSR desktop size, for example 3072x1728.
  - Stream resolution (menu or Settings → Picture) can cap the width at 2560 or 1920; the aspect
    ratio follows the window. Requests stay within 640x360 to 7680x4320 and are even.
  - When the window's size changes (resize, maximize, fullscreen, another monitor, a display or DPI
    change), the viewer sends `ViewSize` (0x15) once the size has been stable for 400 ms, never
    during a resize drag: the Mac host rebuilds its virtual display for each one.
  - The title bar shows `view WxH`.
  - Video that matches the window, or fits within about 6% of it, is drawn 1:1 and centered, never resampled.
  - `GLIDE_VIEW=WxH` pins the reported size.
- `--bench` pairs on the console: it prints the code and asks `[y/N]` (pipe `y` into it to script it;
  `GLIDE_PAIR_CONFIRM=yes|no` works in `test-hooks` builds only).
- `--listen [PORT]` is reverse connect. It binds `0.0.0.0:PORT` (default 7420) and accepts the host's
  connection (`glide-host --connect PC:PORT`). The GUI viewer accepts again after each disconnect; `--bench` accepts only once. The protocol is unchanged: the viewer still writes first (it is the Noise initiator).
  Use this mode when the firewall blocks PC → Mac. A Windows Firewall rule on the PC can then allow
  only the Mac's address to reach `Glide.exe`. Such a rule is bound to the exe's path, so
  keep the exe at that path.
- `--mode` takes one of three values:
  - `fast`: 4:2:0 only.
  - `sharp`: 4:4:4 on every frame.
  - `hybrid` (protocol v1.1, §3.1): 4:2:0 while the screen changes, plus a 4:4:4 refinement layer once it settles.

  The default is `hybrid` when this PC can decode HEVC 4:4:4, otherwise `fast`.
  The client advertises HEVC and HEVC 4:4:4 only if the embedded test clips actually decode on the GPU
  (`src/win/decoders.rs`; the result is kept in `decoders.json`), and H.264 always. If `sharp` or `hybrid` is requested without that capability, the client falls back to `fast`.
- Canvas model (§3.1): every decoded layer is converted into a video-sized RGB10A2 canvas, and each present draws that canvas.
  - Base-layer frames that carry update rects (and are not keyframes) are applied with scissor rects only.
  - Sharp-layer frames are decoded by a second, independent decoder (AYUV output) and replace the whole canvas.
  - Resizing or exposing the window re-presents the canvas without needing a new frame.
  - The title bar shows `hybrid [4:4:4]` while the sharp layer is on screen, along with sharp and rect frame counts.
- **Viewer hotkeys.** These are handled locally and never sent to the host.

  All the letter hotkeys use **Ctrl+Alt+Shift**, which arrives on the Mac as Cmd+Option+Shift, a combination
  that Mac apps rarely bind. They are matched on the physical keys, before the Ctrl→Cmd remap. Each hotkey shows a short toast at the bottom of the window.

  | keys | action |
  |---|---|
  | F11, Alt+Enter, Ctrl+Alt+Shift+F | toggle borderless fullscreen (remembered per monitor) |
  | Ctrl+Alt+Shift+H | toggle the stats overlay (HUD), saved in the config |
  | Ctrl+Alt+Shift+M | cycle the mode fast → hybrid → sharp (`SetMode`; saved, and used for reconnects). Only fast is available if this PC can't decode 4:4:4 |
  | Ctrl+Alt+Shift+K | release the keyboard: the low-level hook is removed, `ReleaseAll` is sent, and keys stay on Windows (Alt+Tab, Win, Alt+F4…). Press again to recapture |
  | Ctrl+Alt+Shift+R | request a keyframe |
  | Ctrl+Alt+Shift+D | disconnect and reconnect immediately (in listen mode, the host redials within about 2 s) |
  | Ctrl+Alt+Shift+A | mute / unmute audio (saved in the config) |
  | Ctrl+Alt+Shift+V | paste files copied in Finder: asks the Mac (`FilePull`) and saves them to `download_dir` |
  | Ctrl+Alt+Shift+X | cancel the running file transfer(s) |
  | Ctrl+Alt+Shift+L | latency test on/off: read the host's test pattern (`glide-probe --pattern-only`) back from the picture; switching it off writes a JSON report to `%TEMP%` ([`docs/LATENCY.md`](../docs/LATENCY.md)) |
  | Ctrl+Alt+Shift+→ / ← | show the next / previous Mac display (left to right), if the Mac has several. Also Glide menu → Display ▸ Next / Previous display (and the title-bar menu). The choice is remembered per host and re-selected on reconnect |
  | Ctrl+Alt+Shift+G | relative mouse for games and 3D apps: the pointer is hidden and held in the window, and raw mouse motion goes to the Mac as deltas (`MouseDelta`, PROTOCOL.md §3.6). Press again, or leave the window, to exit. Needs a host that sends `InputCaps` |
  | Ctrl+Alt+Shift+Space | open the Glide menu at the mouse pointer |

  While the window has focus and the keyboard is captured, a low-level keyboard hook sends Win, Alt+Tab, Alt+Space and similar keys to the host.
  To leave the window, click outside it, press Ctrl+Alt+Shift+K, or press Ctrl+Alt+Del, which cannot be intercepted
  (keys held at that moment are released on the Mac when the secure desktop takes the keyboard).
- **Input details** (PROTOCOL.md §3, §3.6). With a host that sends `InputCaps`:
  - Scrolling keeps its source: a notched wheel arrives as Mac line scrolling (3 lines per notch), a precision
    touchpad or high-resolution wheel as smooth pixel scrolling with gesture phases. *Natural scrolling* reverses both.
  - Caps Lock and Num Lock stay with Windows (the PC's LEDs stay right) and their state is sent to the Mac.
    With Num Lock off, keypad keys are Home/End/arrows/… on the Mac too.
  - Play/pause, next, previous and stop go to the Mac. Volume and mute keys stay on this PC, where the Mac's sound plays.
  - Older hosts get the previous messages (`MouseWheel`, `Key`), and the keys behave as before.
- **Connection bar and Glide menu.** A bar at the top center of the window shows which computer it is (`src/ui/session.rs`, `src/win/connbar.rs`).
  - **Showing it:** move the mouse to the top edge (about 4 px) of the middle third of the window. This works windowed and fullscreen. The corners are excluded, so reaching for the Mac's menu bar there doesn't trigger it.
  - **Hiding it:** it hides 1.5 s after the mouse leaves. *Pin connection bar* keeps it visible, and the pin is saved as `bar_pinned`.
  - **On it:** a dot (connected or not), the computer's name, a key while this PC's security keys are in use there, a plug with the number of attached USB devices, and a button for full screen. In full screen, where there is no title bar, also Minimize and Close.
  - While the mouse is over the bar, mouse input is not sent to the Mac. While a mouse button is held (a drag on the Mac), the bar neither appears nor captures input.
  - **Opening the menu:** click the bar and the Glide menu opens below it. Ctrl+Alt+Shift+Space opens the same menu at the pointer. Glide draws it itself (`src/ui/menu.rs`), in Windows' dark or light mode. A submenu opens in place, with its name at the top to go back. Arrow keys, Home, End, Enter, Esc and the underlined letters work as in any menu; a click elsewhere closes it, and nothing done in it reaches the other computer.
  - **Menu items** (`src/menu_model.rs`):
    - Display ▸ which Mac display to show: Automatic (Mac's main display), one item per display, Next / Previous display. Also in the title-bar (system) menu. With several displays the bar names the one shown, e.g. `mac · DELL U2723QE (2/3)`.
    - Picture ▸ stream mode (Fast / Hybrid / Sharp), [video bitrate](../docs/USER_GUIDE.md#choosing-between-responsiveness-and-detail), stream resolution (Match window / Up to 2560 wide / Up to 1920 wide), Refresh picture, Stats overlay, Latency test.
    - Mac display mode ▸ (not when the host says it isn't a Mac, PROTOCOL.md §3.8) Automatic (keep Mac's resolution) / Crisp / Retina / Smooth (each switches the Mac's resolution for the session) / Don't change Mac's resolution, plus a "Now: 1920×1080 Retina" line. This uses `SetDisplayPreference` / `DisplayInfo` (PROTOCOL.md §3.3), applies for the current session, and is disabled for hosts that don't send `DisplayInfo`.
    - Send to Mac ▸ (the same) Spotlight (Cmd+Space), Mission Control (Ctrl+Up), App switcher (Cmd+Tab), Force Quit (Cmd+Opt+Esc), Lock screen (Ctrl+Cmd+Q), Screenshot (Cmd+Shift+5).
    - Files ▸ Send files / Send folder to the Mac… (enabled while the host accepts files), Receive files copied on the Mac, Cancel file transfer, Open received files folder.
    - USB devices on *host* ▸ (when this PC allows it; see docs/USB_REDIRECTION.md).
    - Input ▸ Ctrl as Command (Win as Control), Natural scrolling, Relative mouse (games, 3D), Release keyboard. The first two are saved
      (`ctrl_as_cmd`, `natural_scrolling`).
    - Directly in the menu: Use this PC's security keys on *host*, Clipboard sync, Mute audio, Fullscreen, Pin connection bar, Reconnect, Disconnect/Connect, Computers…, Settings….
  - **Clipboard sync** can be switched at runtime and is saved as `"clipboard"`. Off means the clipboard listener is removed and nothing is sent or applied; the host is told (`ClipboardSwitch`, PROTOCOL.md §5) and sends nothing either. A host without caps bit 24 only learns of it from the next ClientHello, so turning it on in a session with such a host that started with it off reconnects once.
  - **System menu:** the main items are also in the window's system menu (title-bar right-click, or Alt+Space while the keyboard is released): Glide menu…, Stream mode ▸, Video bitrate ▸, Stream resolution ▸, Mute audio, Stats overlay, Fullscreen, Refresh picture, Reconnect, Settings….
- **Stats HUD** (off by default): a small translucent panel in the top-left corner. It shows:
  - host name;
  - how long this connection has lasted and the video received in this window;
  - fps, decode ms and RTT; and, while the picture moves, how busy the decoder is once decoding takes
    more than 90 % of the time. That is measured, not compared with the frame rate that was asked for.
    A smaller stream resolution can help;
  - Mbps and the video size and codec;
  - the mode and the current layer (4:2:0/4:4:4), with sharp and rect frame counts;
  - the view size, the decoder, and the Mac's display mode and preference;
  - audio latency and underruns, or "muted".

  The HUD, the bar, the notes and the status in the middle of the window are drawn like Glide's other windows (`src/ui/session.rs`), into a texture only when they change, and blended 1:1 over the video, so they stay crisp.
  The window title now shows only `<host> — Glide`; the stats moved to the HUD.
- **Audio** (protocol §3.2): the other computer's sound plays on this PC's default output device. On by default; `--no-audio`
  turns it off (the viewer then doesn't advertise it, so the host doesn't even capture audio).
  - **Ctrl+Alt+Shift+A**, the tray menu or the window menu's *Mute audio* mutes/unmutes. The host stops sending while
    muted. Mute is saved in the config (`audio_muted`), so it persists across reconnects and restarts. Config `"audio": false` is the same as `--no-audio`.
    (The audio branch's Ctrl+F11 was dropped to keep all viewer hotkeys on Ctrl+Alt+Shift; Cmd+F11 now reaches the Mac.)
  - Glide starts with uncompressed 48 kHz stereo PCM (1.5 Mbit/s) and can switch to Opus on slower connections.
    Playback uses event-driven WASAPI shared mode on an MMCSS "Pro Audio" thread. The jitter buffer adapts to
    network delays and the output device's requests (see [protocol §3.2](../docs/PROTOCOL.md#32-audio-v12-opus-v125)).
  - Both playback and sharing this PC's sound follow the Windows default output. If you unplug the last
    output, Glide retries until one is available. When sharing your microphone, Glide follows the Windows
    default input for calls. Changing speakers alone doesn't switch microphones.
  - The stats HUD (Ctrl+Alt+Shift+H) shows `audio N ms` (estimated host capture → speaker, from the ping clock sync), underruns, or "muted".
  - Tuning (environment): `GLIDE_AUDIO_TARGET_MS` (minimum jitter target, automatic by default), `GLIDE_AUDIO_FILL_MS` (audio kept
    queued in the device, default 16), `GLIDE_AUDIO_LOWLAT=1` (IAudioClient3 minimum engine period, if the device
    supports one below 10 ms; the CORSAIR headset doesn't).
- Modifier remap (on by default; turn it off with `--no-ctrl-as-cmd`): Ctrl → Command, Win → Control, Alt → Option. Only for a Mac: a host that says it is a PC or a Linux computer gets the keys as they are.
- When a key is held, its typematic repeats are sent as repeated `Key down=1` messages.
- **Clipboard sync** (PROTOCOL.md §5; off with `--no-clipboard`): text and images, both directions,
  while connected to a host that answers caps bit 8 or 24 with `ClipboardCaps`.
  - Only changes made while connected are sent; connecting doesn't push either clipboard.
  - PC → Mac: CF_UNICODETEXT (CRLF → LF) if there is text, else the registered "PNG" format, else
    CF_DIB converted to PNG on a worker thread. Mac → PC: CF_UNICODETEXT (LF → CRLF), or
    "PNG" + CF_DIB (translucent pixels composited over white in the DIB).
  - Max 16 MiB per clipboard; bigger content is not sent (logged, never truncated). Received
    images are checked (PNG signature, IHDR ≤ 64 Mpx) before decoding.
  - Content that password managers mark private (`ExcludeClipboardContentFromMonitorProcessing`,
    `Clipboard Viewer Ignore`, `CanIncludeInClipboardHistory`/`CanUploadToCloudClipboard` = 0)
    is not sent unless `--clipboard-sync-secrets`, `GLIDE_CLIPBOARD_SYNC_SECRETS=1` or config
    `"clipboard_sync_secrets": true` (Settings → Clipboard) is set.
  - Echo suppression: our own writes are recognized by `GetClipboardSequenceNumber()` / clipboard
    owner, plus a content hash, so nothing ping-pongs.
  - A private item from the host is removed from this clipboard when sync goes off, the connection ends
    or Glide quits, if it is still there: no clear can arrive any more.

- **File transfer** (PROTOCOL.md §6; off with config `"file_transfer": false`), while connected to
  a host that sent `FileCaps`:
  - Drop files/folders from Explorer on the window (`win::drop`, an OLE drop target), or Glide menu →
    *Send files to the Mac…* / *Send folder to the Mac…* (`IFileOpenDialog`, multi-select) → sent to
    the Mac's `~/Downloads/Glide`. Folders are sent recursively; symlinks/junctions are skipped (a
    toast says so). The UIPI message filter is never relaxed: if the viewer runs elevated, Windows
    blocks drops from a normal Explorer and a toast points to the menu's pickers instead.
  - Files that aren't on the disk (a mail or attachment from Outlook, the inside of a zip: `CFSTR_FILEDESCRIPTORW`)
    are first written to `%TEMP%\glide-drops\<pid>-<n>`, because an offer needs every size, and sent from
    there. In the background if the program can do that, else the window waits. The folder is deleted once the
    transfer is over, or at the next start if Glide ended before that. If another computer is connected by the
    time they are fetched, nothing is sent.
  - The Glide menu also has *Receive files copied on the Mac* (= Ctrl+Alt+Shift+V), *Cancel file
    transfer* (only while one runs) and *Open received files folder*.
  - Ctrl+Alt+Shift+V pulls what was copied in Finder; the Mac's *Send Files to Viewer…* pushes.
    Files go to `download_dir` (default `<Downloads>\Glide`, the real Downloads known folder),
    with sanitized names, never overwriting (`a (2).txt`), verified by SHA-256 before the rename,
    and marked with Mark-of-the-Web (`Zone.Identifier`, ZoneId=3). Nothing is opened.
  - **Ctrl+V in Explorer** (PROTOCOL.md §6.7) pastes files copied in Finder into that folder, while
    clipboard sync and `file_receive` are on and the host is new enough. A copy puts an OLE data
    object with a `FileGroupDescriptorW` and one `IStream` per file on the clipboard; names are asked
    for when something reads the descriptor, contents when it reads a stream. It lives on its own
    thread, so neither window waits for the other. It leaves the clipboard when the connection ends,
    something else is copied on the Mac, or clipboard sync goes off.
    - Every file gets Mark-of-the-Web: the descriptor lists `<file>:Zone.Identifier` after each file, and
      Explorer writes it like any other. (The `ZoneIdentifier` clipboard format alone marks only the
      first entry.) Explorer's item count includes the marks. The list is the same for every reader, so
      an entry's number never changes its meaning. Explorer skips a mark that is answered with
      "cancelled" and goes on, which happens in two cases:
      - The same paste didn't copy that file, because the user chose to keep their own or reading it
        failed. Explorer asks for the mark anyway, and the user's own file stays as it was.
      - The drive can't store marks (exFAT, FAT32) and Explorer would stop at the first. Only a paste
        that announced itself (`StartOperation`) from an Explorer window showing a folder on such a
        drive counts, with the keyboard in that folder (`src/win/paste_target.rs`). In any doubt the
        mark is given, so a paste into such a drive any other way (the navigation pane, the desktop,
        another program) stops at the first mark.

      Pastes are told apart by the calling thread (`Pastes` in `src/paste.rs`), so two at once don't
      affect each other.

      Known limit: Explorer writes a mark after its file, so a cancel in Explorer between the two
      leaves that one file complete but unmarked, unless it is the first (`ZoneIdentifier` covers
      that one). Glide can't add it, because a paste doesn't say where the files go. Assume the same
      if Glide quits at that moment.
    - Reading the clipboard doesn't start a transfer: the item carries the formats that tell clipboard
      history, cloud clipboard and managers to skip it, and asking for the contents without a file
      index (what a program that saves every format does) is refused. A program that reads the names
      gets the names. One that deliberately opens the streams, as Explorer does, can't be told from
      a paste.
    - Explorer shows progress and its own cancel button; Ctrl+Alt+Shift+X cancels too. A cancel, a lost
      connection, a wrong SHA-256 or a file that changed on the Mac is a read error for Explorer.
  - **Files copied on this PC, pasted on the controlled PC** (PROTOCOL.md §6.8, the way back): while
    clipboard sync and `file_transfer` are on and that PC is new enough, it is told that files were copied,
    and how many. It asks for names and contents when something there pastes them. It gets only what is on this
    clipboard or what it had begun to list, nothing while this PC is locked, and nothing with a view-only session.
  - A toast line shows progress; Ctrl+Alt+Shift+X or the tray's *Cancel file transfer* cancels.
    When files arrive, a tray notification appears: clicking it selects them in Explorer (tray →
    *Open received files folder* does the same later).
  - Chunks go through `Sender::send_bulk`: they yield to every pending input/control message, so
    keys and mouse never wait behind more than one 256 KiB chunk.

- **Security keys: SSH agent forwarding** (experimental, PROTOCOL.md §7, docs/SECURITY_KEYS.md;
  off unless config `"security_keys": true`, and the Mac host must offer it: Glide 0.8.5 or later). Lets `ssh` and
  git signing on the Mac use the keys in this PC's SSH agent (the Windows OpenSSH Authentication
  Agent, `\\.\pipe\openssh-ssh-agent`), including a YubiKey's `-sk` keys:
  - Off at the start of every session. When the Mac offers it, the Glide menu shows *Use this PC's
    security keys on <Mac>*; switching it on is for this session only. While on, the connection
    bar and the title show a key.
  - Every signature asks first, in a native dialog outside the video: who asks (the Mac as this
    PC saved it), what is signed (an SSH login and its user, a git or other `SSHSIG` signature),
    the key, and for a login the server's host key as the agent verified it through
    `session-bind@openssh.com` (named from `%USERPROFILE%\.ssh\known_hosts`). *Allow once*, *Allow
    for 5 minutes* (same key, operation and verified server) or *Deny* (the default; Esc, or 60 s
    without an answer). The Allow buttons only work once the dialog has been in the foreground for
    a second. A security key still needs its touch. Each allowed signature shows a toast.
  - Only listing keys and signing reach the agent: adding, removing and locking keys from the Mac
    are refused. One dialog at a time (a second request meanwhile fails); 10 dialogs a minute or 3
    denials in a row turn forwarding off for the session.
  - Test hook (`test-hooks` builds only): `GLIDE_SECKEY_CONFIRM=once|window|deny` answers the
    dialog.

The GUI command for the real host (run it in the interactive desktop session, e.g. from a shortcut):

```
%USERPROFILE%\glide\Glide.exe
```

Add the Mac in the Glide window and click Connect. Then pair: on the Mac choose Glide Host →
*Pair New Viewer…* (or `glide-host --pair`), then confirm the code on both screens.

### Headless modes (these work over SSH in session 0)

- `--audio-selftest [SECONDS]` opens the default output device exactly like the viewer and runs the real render path
  on **digital silence** (inaudible) for N seconds (default 3). It prints JSON with the output devices, the mix format,
  engine event cadence, device queue, `device_starved` (device ran dry) and jitter-buffer underruns.

- `--probe` prints JSON with:
  - the decoder MFTs (HEVC, H.264, AV1),
  - the D3D11 video decoder profiles and the output formats each supports,
  - whether the HEVC MFT accepts a Main 4:4:4 input type,
  - real decodes of the embedded clips (Main, Main10, RExt 4:4:4 8-bit and 10-bit, RExt 4:2:2 10-bit, H.264), with CPU readback statistics,
  - `hevc444_decode`, a `verdict` and `claims`, what the viewer asks hosts for.
- `--bench N` connects, decodes for N seconds and prints one JSON line. The fields are:
  - frames, fps, keyframes, bytes, mbps;
  - `decode_ms` for the base layer (decode + copy, timed to GPU completion);
  - `layers`, which holds base and sharp frame counts, `sharp_decode_ms`, `rect_frames`, `avg_rects` and rect area %;
  - `rtt_ms`;
  - `e2e_capture_to_decoded_ms`, estimated from the ping/pong clock offset and counting base-layer frames only (refresh and sharp frames are excluded);
  - `audio`: format, frames, lost frames, and `capture_to_arrival_ms` for audio frames (null if the host sent no audio);
  - `latency`: `host_timing` (the host sends `FrameTiming`, PROTOCOL.md §3.4), `breakdown` (distributions of every
    stage: capture → callback, encode, network, queue, decode, capture → decoded; see `docs/LATENCY.md`) and `clock`
    (min RTT, drift ppm);
  - `udp`: frames that came over UDP, frames given up on, and keyframes asked for after a loss;
  - errors.
- `--clipboard-selftest` exercises the real Win32 clipboard path (apply, read back, CRLF, PNG/DIB,
  echo suppression, external changes) on hidden windows and prints one line per check. Session 0
  has its own clipboard, so running it over SSH doesn't touch the desktop user's clipboard.
- `cargo test --lib win::paste -- --ignored --test-threads=1` (Windows, in CI too) pastes from a fake Mac
  through the real clipboard and the shell's own *Paste*. It replaces your clipboard. So does
  `cargo test --lib win::clipboard -- --ignored --test-threads=1`: clipboard sync as host and as viewer.
- Checking a paste in Explorer on a real PC, with this version on both computers and a session open
  (about 15 minutes):
  1. In Finder, copy a folder with a few files in subfolders and one file over 2 GB. Wait 10 s: the
     viewer's transfer line stays away. Press Win+V: the files aren't in the history.
  2. Press Ctrl+V in an Explorer folder. Explorer shows its progress; meanwhile its window, a second
     Explorer window and the Glide window (video, typing) stay responsive.
  3. Compare a file (`shasum -a 256` / `Get-FileHash`), check the modified times, and
     `Get-ChildItem -Recurse -File | Get-Content -Stream Zone.Identifier` says `ZoneId=3` for every
     file.
  4. Paste again into the same folder: Explorer asks about replacing. *Copy and Replace* works;
     after *Don't copy* your own file has its old time and no new mark.
  5. With an exFAT or FAT32 USB drive: paste into a folder on it, no errors. Then, **most important**,
     with that folder still shown, right-click a folder on `C:` in the navigation pane and choose
     *Paste*: every file there must be marked (step 3).
  6. Paste the big file and cancel in Explorer; again, and cancel with Ctrl+Alt+Shift+X; again, and
     disconnect (Ctrl+Alt+Shift+D); again, and quit Glide. Each time no file of the full size may be
     left; after the last three an error appears and Explorer stays usable.
  7. Paste a few hundred small files and cancel halfway: every file is marked. The last may lack its
     mark if the cancel fell right between the two (known limit, see above); no other may.
  8. Copy three files, paste them, change the second on the Mac and paste into an empty folder: an
     error appears, and no empty or partial second file is left. Copy them again: they paste.
  9. Copy text on the Mac: Ctrl+V in Explorer does nothing, in Notepad it pastes the text. Copy text
     on the PC: it pastes on the Mac.
  10. Turn Clipboard sync off in the Glide menu after a copy: Explorer's Paste is greyed out.
  11. Copy files and press Ctrl+Alt+Shift+V: they land in `Downloads\Glide`.
  12. With an older version on either side, only step 11 works, and nothing else changed.
- Test hooks for the viewer. The ones that answer dialogs, dump captures or act for the user
  (`GLIDE_PAIR_CONFIRM`, `GLIDE_PROMPT_DUMP`, `GLIDE_CONNS_DUMP`, `GLIDE_DUMP_FRAME`,
  `GLIDE_DUMP_MENU`, `GLIDE_TEST_ACTIONS`, `GLIDE_TEST_SEND_FILES`, `GLIDE_CLAIM_HEVC`, `GLIDE_LOSE_DEVICE`, `GLIDE_STUCK_DRAWING`) only work in a build with the
  `test-hooks` cargo feature (`cargo build --release --features test-hooks`); a normal build ignores them
  and says so once at startup, so a variable left set (for example with `setx`) can never confirm a
  pairing by itself.
  - `GLIDE_EXIT_AFTER=SECONDS` closes the window automatically and prints stats.
  - `GLIDE_DUMP_FRAME=path.bmp` writes the last rendered frame.
  - `GLIDE_OFFSCREEN=1` forces offscreen rendering. This is automatic in session 0, where no swap chain can be created.
  - `GLIDE_TEARING=1` presents with `ALLOW_TEARING`.
  - `--latency-test` / `GLIDE_LATENCY_TEST=1` starts in latency test mode (Ctrl+Alt+Shift+L); `GLIDE_LATENCY_OUT=path`
    sets where the report goes (default `%TEMP%\glide-latency-<time>.json`). Offscreen (session 0) it measures up to
    `Present()`; scan-out times need a real swap chain.
  - `GLIDE_CONFIG_DIR=dir` uses another config folder. Use it for tests, so the real `%APPDATA%\Glide` is never touched.
  - `GLIDE_TEST_ACTIONS=mode,keyframe,hud,fullscreen,keyboard,reconnect,pullfiles,cancelfiles` fires those hotkey actions one at a time, every `GLIDE_TEST_ACTIONS_MS` (default 1500 ms).
  - `GLIDE_TEST_SEND_FILES=C:\a.bin;C:\folder` sends these to the host once it sent `FileCaps` (drag & drop can't be scripted over SSH). Point `download_dir` into a test folder (config in `GLIDE_CONFIG_DIR`).
  - `GLIDE_PAIR_CONFIRM=yes|no` answers the pairing dialog once its confirm button is enabled (about 1.3 s; and the `--bench` console prompt); `GLIDE_PROMPT_DUMP=x.bmp` captures the dialog first.
  - `GLIDE_CLAIM_HEVC=1` makes the clips for HEVC 4:2:0 and 4:4:4 count as decoded where nothing is known yet, to test the way back to H.264 (`tests/any_pc.py`).
  - `GLIDE_LOSE_DEVICE=N` acts N times as if the graphics device were lost, every 60 pictures.
  - `GLIDE_STUCK_DRAWING=1` acts as if the graphics driver never answered again.
  - `GLIDE_NO_TRAY=1` skips a `--viewer` window's tray icon.

## The host agent: control this PC from a Mac

The host agent (`Glide.exe --host-agent`; 0.7's `glide-host.exe`) is the reverse direction
(`../docs/WINDOWS_HOST.md`): the PC is the **host** (Noise responder) and a Mac running Glide Viewer
controls it. Same wire protocol (`../docs/PROTOCOL.md`), hybrid and sharp mode on NVIDIA cards, otherwise fast mode:
hardware H.264, or HEVC when the viewer decodes it, 4:2:0, keyboard, mouse, wheel, cursor shape and position,
Ping/Pong and a display picker. A viewer that supports multiple streams can also open each display
in its own window.

```
Glide.exe --host-agent [--port N] [--bind ADDR | --tailscale-only] [--no-tailscale] [--pair] [--name NAME]
                       [--bitrate KBPS] [--test-mode] [--allow-elevated]
Glide.exe --host-agent --paired | --unpair NAME|KEY | --identity | --tailscale-status | --firewall-status | --version
```

| flag | |
|---|---|
| `--port N` | TCP port (default **7421**, so it doesn't collide with the viewer's 7420; host.json `"port"`) |
| `--bind ADDR` | listen address (default `0.0.0.0` and `[::]`; host.json `"bind"`) |
| `--tailscale-only` | listen only on this PC's Tailscale IPv4 (else IPv6); nothing listens while Tailscale isn't running (host.json `"tailscaleOnly"`; not with `--bind`; `../docs/TAILSCALE.md`) |
| `--no-tailscale` | don't show the Tailscale address first for this run (host.json `"preferTailscale": false` turns it off for good) |
| `--tailscale-status` | print this PC's Tailscale status and the computers it sees, then exit |
| `--firewall-status` | print what This computer's firewall check finds for `Glide.exe` and the port (`allow=N block=N public=0\|1 custom=0\|1` and a summary), then exit; changes nothing |
| `--pair` | open the pairing window for 2 minutes at start |
| `--name NAME` | name shown on the Mac (default the computer name; host.json `"name"`) |
| `--bitrate KBPS` | fixed bitrate (default automatic: about 0.13 bit/pixel/frame, ≈ 29 Mbps H.264 at 1440p60, 6–80 Mbps) |
| `--test-mode` | handshake + ServerHello + Pong only: no capture, no input (diagnostics; also runs on Linux/macOS) |
| `--paired` / `--unpair NAME\|KEY` | list / remove paired computers and exit (a running host ends that computer's session within about a second) |
| `--identity` | print this PC's key fingerprint and exit |
| `--allow-elevated` | start even when run as administrator (refused otherwise: paired Macs could control elevated windows) |

Normally the app runs it: turn on **Allow this computer to be controlled** in This computer
([guided setup](../docs/WINDOWS_HOST.md#set-up-both-directions)). The agent refuses to start
(exit code 4) while the `AllowControl` policy turns control off, and exits (code 3) when another
agent already runs for this user, so stop the switch before running it by hand from a terminal.
The printing options (`--paired`, `--identity`, …) work either way.

**Pairing.** Open the pairing window (This computer → *Pair a computer*, tray → *Pair a computer…*, type `pair`
in the console, or start with `--pair`), then connect from the Mac. The Mac shows a 6-digit code, and the PC asks for it: type it in the
pairing window, which shows the Mac's address, its name and both key fingerprints (*Pair* needs the whole code
and is off for the first second). Both sides must confirm within 60 s. Without an interactive desktop (SSH) the console asks instead: type
the code the Mac shows, or `no` (with no console either, the pairing is declined and logged). One successful
pairing closes the window.

**While running.** The agent has no window or tray icon of its own: This computer and the app's tray show its
status, the paired Macs (*Remove…*) and the running managed session (*End the managed session*, see *Managed
mode*). Started from a terminal, it also takes console commands: `pair`, `paired`, `unpair NAME|KEY`, `status`,
`tailscale` (or `peers`), `end`, `quit`, and logs to the console (stderr); start it with
`start /wait Glide.exe --host-agent` (cmd) or `glide-host.exe` with options, which waits. Started by the app it
logs to `%LOCALAPPDATA%\Glide\host.log` (moved to `host.log.1` past 2 MB). One session at a time; a newly authenticated Mac replaces the current one, except a managed (Glide
Cloud) session, during which a LAN Mac is answered AuthResult 5 (busy). Before authentication: at most 16
handshakes at once and 4 per address (IPv4) or /64 (IPv6), 2.5 s for the first flight and 5 s in total, records
up to 64 KiB. Failed handshakes and rejected viewers back off per address (1 s doubling to 60 s, HostPreamble
status 3; a whole IPv6 /64 once 8 of its addresses fail within 10 minutes, PROTOCOL.md §2.5); opening the
pairing window clears that.

**Files.** `%APPDATA%\Glide\host.json` (`pairedViewers` `[{name, key, paired}]`, `port`, `bind`, `name`,
`preferTailscale`, `tailscaleOnly`; other keys are kept) and `%APPDATA%\Glide\host-identity.dpapi` (this PC's X25519 key, DPAPI current user; an
unreadable file is an error, never replaced: delete it to make the PC a new, unpaired host). `GLIDE_CONFIG_DIR`
uses another folder.

**Displays.** Automatic follows the primary monitor. Picking a monitor keeps the stream on it when
the desktop is rearranged, including when it moves left of or above the primary. Mirrored monitors
share one entry. If the selected monitor goes away, Glide shows the primary and switches back when
the selected monitor returns. If a switch fails, Glide retries and returns to the previous display
when it is still available.

**Pipeline.** DXGI Desktop Duplication of each streamed monitor on its own adapter (re-created after `DXGI_ERROR_ACCESS_LOST`) → our
own BGRA copy (with Windows HDR on: an FP16 scRGB copy, tone-mapped to BGRA sRGB by a pixel shader, see below) → D3D11 video processor scales to the encoded size (width ≤ min(monitor, viewer `view_w`, 3840),
aspect kept, even) and converts to NV12 BT.709 limited → Media Foundation encoder MFT (hardware first, on the
capture GPU; the Microsoft software MFT as fallback), low-latency, no B-frames, CBR, keyframes on demand, Annex-B
with parameter sets in-band. The host paces changes and requested keyframes at the viewer's `max_fps`
(10–144, default 60). It waits on the hardware encoder for up to one frame period, capped at 16 ms,
then resumes capture and collects late output. In Fast mode, when motion stops for 120 ms, the hardware
encoder can refine the last picture up to ten times while the sender has room. An isolated screen change
doesn't trigger this. These frames keep the original capture time and carry the refresh flag.
Hybrid mode uses its 4:4:4 sharp picture instead.
`SetMode` changes the bitrate (1–200 Mbps, 0 = automatic) and frame rate on the fly.
`VideoConfig.scale` is the monitor's DPI scale.
Input uses SendInput (scancodes, absolute mouse over the captured monitor, X buttons, wheel in 1/120 notches).
Capture and input use physical desktop pixels, including negative coordinates for monitors to the left or
above the primary. The host checks the captured monitor's position, rotation and DPI every half second,
even if the desktop image stays the same. A change restarts capture and updates the pointer mapping.
The cursor comes from Desktop Duplication or, for rotated or multiple displays, from polling Windows.
Cursor shapes scale with the encoded picture. The monitor's DPI doesn't scale the pointer coordinates.

**HDR desktops.** With "Use HDR" on for the captured monitor (`IDXGIOutput6::GetDesc1` reports the HDR10
color space; checked whenever the duplicator is created and every 5 s), the desktop is duplicated as
`R16G16B16A16_FLOAT` (scRGB) instead of BGRA8, whose conversion by Windows looks washed out. A pixel shader maps
it to BGRA8 sRGB, only over the regions that changed: scRGB × 80 / *SDR white* (Windows' "SDR content
brightness", read with `DisplayConfigGetDeviceInfo`; 203 nits if unavailable, re-read every 5 s), so SDR
windows and text come out as they would on an SDR desktop; out-of-gamut colors are desaturated at constant
luminance; colors brighter than SDR white keep their hue and turn paler instead of clipping per channel
(`host::hdr`). The stream stays SDR (BT.709, 8-bit). The log says once per capture start whether HDR is on,
the capture format and the SDR white level. If the shader can't be built, HDR desktops fall back to BGRA8.

**Limits.** A normal user process can't see or control the **secure desktop**: UAC prompts, the lock screen and
the sign-in screen. While one is up the stream pauses (capture fails with an access error) and input is ignored;
the host agent logs it, tells the viewer (PROTOCOL.md §3.7), retries every 0.5 s and resumes on its own. Input into windows of elevated programs is also
blocked: the host agent refuses to start elevated (it logs why and exits) unless `--allow-elevated` is given,
since paired Macs could then control administrator windows; with UAC off it starts as before. Windows Firewall must allow inbound TCP 7421 (Private network). Not yet
tested on real hardware: rotated monitors, every vendor's encoder MFT.

## Managed mode (Glide Cloud)

Organizations deploy both programs with Group Policy or Intune and point them at their Glide Cloud
tenant (`../docs/ENTERPRISE.md`). The policy is read at start from `HKLM\SOFTWARE\Policies\Glide`, then
`HKCU\SOFTWARE\Policies\Glide`: `CloudURL` (REG_SZ, an origin `https://host[:port]` with no path, query
or fragment; plain `http://` only to a loopback IP address; anything else is a configuration error: the
program doesn't enroll and keeps LAN mode off, so a typo can't turn LAN mode back on), `EnrollmentToken` (REG_SZ), `DeviceName` (REG_SZ), `Tags` (REG_MULTI_SZ), `DisableLANMode`
(REG_DWORD). The enrollment values come as one set from the first key that has a `CloudURL` (machine
policy wins, nothing is mixed between the two); `DisableLANMode` applies if either key sets it.

- **Enrollment.** With no stored enrollment (or one for another `CloudURL`) the program enrolls with the
  token and its public key. The result is `cloud-viewer.dpapi` / `cloud-host.dpapi` next to `config.json` /
  `host.json` (DPAPI, current user), with the last org settings, so `lan_mode: false` applies from launch.
  `401 invalid_enrollment_token` and `409 device_revoked` stop it; anything else is retried (5 s doubling to
  10 min, ±20 %).
- **Revocation.** A `revoked` hub frame, or `401 device_revoked` for the device token (a 401 on the hub
  upgrade is confirmed with `GET /v1/device` first; any other 401 is retried, never a revocation, and after
  3 in a row the program shows "credentials refused"), deletes the credentials but keeps `{cloud_url, revoked: true, settings}` in the file: the last org settings (e.g.
  `lan_mode: false`) keep applying, across restarts, and the program doesn't enroll again until the
  `CloudURL` changes; removing the `CloudURL` deletes the record.
- **Transport.** WinHTTP: the system proxy (automatic proxy / PAC), the Windows certificate store (an
  organization's TLS-inspection root works), TLS 1.2+, redirects refused. The hub WebSocket reconnects
  (1 s doubling to 60 s, ±20 %); on each connection the program refreshes its name, tags and org name with
  `GET /v1/device`; heartbeat at the first hub connection, then every 6 h; client audit events (files sent and
  received, clipboard transfers without contents, a session ended locally, relay and handshake errors) are
  batched every 10 s, or at once when 100 wait (an event refused with a 4xx other than 401/429 is dropped, the
  rest of its batch isn't; `../docs/ENTERPRISE.md` §9 has the limits).
- **Display strings.** Names, emails, device, host and org names from the cloud are shown without control,
  format (bidirectional, zero-width…), separator, tag or variation-selector characters; long emails are
  shortened in their local part so the real domain stays visible.
- **Viewer.** The Glide window (*Organization…*) and a `--viewer` window's tray: *Sign in to your organization…* opens the browser on the
  sign-in page (only an `https` page on the `CloudURL`'s host) and shows the code it should display; the
  dialog closes once you approve (device authorization grant; polling backs off on network and server
  errors). The computer list then shows the organization's computers in an
  *Organization* group (online first, "asks for approval", "view only"); the status line shows the
  organization and who is signed in. **Connect** (or **Connect (view only)**) shows "Waiting for NAME to
  approve…" while the person at the host decides, then "Connecting … through Glide Cloud". The session runs
  once: it is never redialed. Whenever the viewer's side closes a session (including failures and the host
  ending it) it tells the cloud (`POST /v1/sessions/{id}/end`). *Sign out* is next to *Sign in*.
- **Host.** An offer is declined as `timeout` once its `expires_at` has passed, as `busy` (without a prompt)
  while another session runs, and as `policy` if it lacks a security field, the app is older than the org's
  `min_app_version` or the relay URL isn't the tenant's own; with `approval: required` the PC shows
  "NAME (email) … asks to see and control this PC" ("see this PC (view only)" for a view-only session;
  Decline is the default, Accept is enabled after 1 s, it declines itself after 50 s). The grant lives from
  acceptance until the earlier of `expires_at` and 120 s later. The app shows the prompt for the agent. While
  a managed session runs, the app's tray menu shows "NAME (email)" and **End the managed session**; console:
  `status`, `end`.
- **Trust.** The viewer pins the host key the cloud names for target `relay:<session_id>`, in memory only.
  The host accepts exactly one Noise session for the session id, from the granted viewer key, never pairs on
  a relay connection, never writes the key to `pairedViewers`, and doesn't charge the relay connection to the
  inbound rate limiter.
- **Permissions.** Enforced on both sides, at the transport (`cloud::perms`): view only drops every input
  message on the host and stops the viewer sending any; clipboard and file data are refused in a
  direction the session doesn't allow, whichever side sends (a refused file offer gets a decline); no audio
  (and no `AudioEnable(true)`) without `audio`. View only also stops `SetDisplayPreference`; the host never
  changes the PC's display mode or resolution for a viewer (the viewer's size only scales the stream). Features a session doesn't allow at all aren't advertised in ClientHello.
- **Org settings.** `lan_mode: false` (or `DisableLANMode`): no LAN listening or dialing (the host closes
  its listeners and ends LAN sessions; the viewer stops at once). `allow_local_pairing: false`: the host's
  pairing window can't open, the viewer won't pair a new Mac or PC.
- **Per-machine install.** Run from the MSI's folder, Glide leaves the Start menu entry and the firewall
  rules to the installer (the MSI adds the **Glide** rule, and the reverse-connect one with
  `REVERSECONNECT=1`); the sign-in entry is the MSI's `HKLM` one with `AUTOSTART=1` or `HOSTAUTOSTART=1`.

Code: `src/cloud/` (platform independent and unit-tested: policy, API types, client, enrollment store,
hub, relay bridge, grants, permissions, settings, audit, sign-in; `winhttp.rs` is the Windows transport),
`src/win/managed.rs` (viewer UI glue), `src/host/win/agent_link.rs` (the agent's prompts, shown by
`src/win/glide_app.rs`).

## Testing without the Mac host

```sh
../tools/make_streams.sh                       # 2560x1440 HEVC 4:2:0 / 4:4:4 / H.264 test streams in tools/streams/
python3 ../tools/mock_host.py --port 7421 --pair 300   # listen mode (client dials in); pairing window open 5 min
python3 ../tools/mock_host.py --connect 192.168.1.60:7421 --once   # dial a `--listen 7421` client
# --pair-confirm yes|no|ask: the mock "Mac" answer to a pairing code (ask = type the PC's code);
# --v1-host: behave like an old v1 host; key/paired list in tools/.mock-host-key, .mock-paired.json
```

For [UDP video (§9)](../docs/PROTOCOL.md#9-udp-video-transport-v110), connect to the mock's LAN
address with a viewer advertising caps bit 19. UDP is off by default. Loopback connections stay
on TCP. The mock tries the same port for UDP and TCP, then offers an ephemeral UDP port if busy.

```sh
python3 ../tools/mock_host.py --udp --pair 300 --udp-loss 5 --udp-reorder 10 --udp-dup 2 --seed 42
python3 ../tools/mock_host.py --udp --udp-abandon       # force a missing delta frame; PASS/WARN on the resync request
python3 ../tools/mock_host.py --udp --udp-ignore-resync # ...then never resync; PASS/WARN on UdpClose reason 2
python3 ../tools/mock_host.py --udp --udp-block         # setup times out after 3 s, video stays on TCP
python3 ../tools/mock_host.py --udp --udp-die-after 10  # cut UDP 10 s after setup; PASS/WARN on UdpClose reason 1
python3 ../tools/mock_host.py --selftest               # includes UDP loopback, no streams or viewer needed
```

`--udp-loss PCT`, `--udp-reorder PCT` and `--udp-dup PCT` drop, delay by 3–8 ms, or duplicate
outgoing datagrams, including probes and retransmissions. Percentages range from 0 to 100.
`--seed INT` (default 1) seeds only the impairment choices.

The fault modes check the viewer and log a `PASS` or `WARN` line:
- `--udp-abandon` withholds fragment 0 of the first delta frame in each epoch, including every
  repair. The viewer must abandon that frame within 500 ms and ask for a resync point
  (`resync_after`). The mock warns if nothing moves past the frame in time, or if the viewer
  skips it without asking.
- `--udp-ignore-resync` does the same, then ignores the request and sends no resync point. The
  viewer must send `UdpClose(epoch, 2)` after 2 s. Without it, the mock warns after 4 s and sends a
  resync point.
- `--udp-die-after SECS` stops all UDP output SECS seconds after setup and pauses the mock's own
  failure detection for 5 s. The viewer must send `UdpClose(epoch, 1)` after 3 s without UDP.
  Without it, the mock warns and falls back to TCP itself.

Only video frames move to UDP. On each configuration change the mock sends the configs and
`VideoPath(1)` over TCP, then starts the new UDP epoch with a base keyframe. On fallback,
`VideoPath(0)` precedes the current configs and a base keyframe on TCP. After a failed setup
or fallback, the mock retries with fresh keys after 10, 30 and 90 seconds. The mock logs the
simulated bitrate target from its rate controller. The test streams are fixed files at 20–25 Mbps,
so the mock paces for whichever is larger: the target or the stream's measured bitrate. Loss can
lower the target to its 2 Mbps floor, but the stream still plays at full speed. Repair activity
(NACKs, retransmissions, tail probes, expired messages) is summarised once a second.

The mock host:
- picks its stream from the client's caps and mode, and streams at 60 fps;
- answers Ping with Pong and sends a synthetic cursor;
- logs input messages;
- handles RequestKeyframe and SetMode;
- with `--switch-every N`, sends periodic VideoConfig switches to exercise decoder reset;
- clipboard (§5): logs every Clipboard the viewer sends; `--clip-text TEXT` / `--clip-png FILE` push a
  clipboard ~2 s after connect (`--clip-every N` repeats), `--clip-bounce` sends each received
  clipboard back once (the viewer must keep it as is and not echo it), `--clip-save DIR` keeps PNGs;
  `--selftest` checks the codec against the §5 reference bytes;
- pasting copied files (§6.7): `--file-copy PATH…` acts as a Finder copy of those files ~2 s after connect
  (`--file-copy-after SECS`); press Ctrl+V in Explorer. `--file-copy-delay-ms MS` slows the paste down,
  `--file-copy-drop-after BYTES` closes the connection midway, `--file-copy-corrupt` sends wrong SHA-256
  values, `--no-file-clip` acts as an older host;
- file transfer (§6, viewer caps bit 11): sends FileCaps and saves files from the viewer into `--file-recv DIR`
  (verifying SHA-256, never overwriting); `--file-send PATH…` offers files ~2 s after connect, `--file-pull PATH…`
  answers Ctrl+Alt+Shift+V, `--file-evil` sends adversarial offers (traversal, absolute paths, device names, `:`
  streams, bidi tricks, bad SHA-256, 1 PiB, file/folder clash) and logs what the viewer did, `--log-pings` logs how
  long each Ping queued (input priority during uploads), `--file-vectors OUT` regenerates
  `docs/file-transfer-vectors.json`;
- in hybrid mode, sends SharpLayerConfig, then each `--hybrid-period` frames (default 60) a 4:4:4 sharp IDR,
  followed by base frames limited to small rects;
- latency (§3.4): after the viewer's `LatencyEnable` it follows every frame with a `FrameTiming` and logs the
  viewer's `LatencyReport`s; `--latency-pattern` (needs ffmpeg with libx265) streams a live-encoded block-code clock
  pattern (`--pattern-size 1280x720`, `--pattern-cell 8`) instead of the files, for checking `--latency-test`
  against ground truth offline (`docs/LATENCY.md`);
- if the viewer advertises audio, streams a continuous 440 Hz sine at -12 dBFS (`--audio-freq`, `--audio-db`,
  `--no-audio`). A pure tone makes every glitch audible. `--audio-burst 1024` mimics ScreenCaptureKit's buffer
  size, `--audio-drift-ppm` a fast/slow host clock, `--audio-jitter-ms` random send delays, `--audio-pattern 2000:1000`
  gaps like the Mac sends while silent.
