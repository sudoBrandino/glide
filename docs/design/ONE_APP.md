# Design: one Glide app per platform

Status: **proposal, for review.** Nothing here is implemented. Written against `main` at
3010171 (Glide 0.7.0 plus #66 and the host console fix).

## Why

After trying 0.7.0 on a Mac and a gaming PC, the owner said: *"the app in whole still doesn't
feel very intuitive. I'm seeing powershell running, on my mac and windows pc theres multiple apps,
etc."*

The goal is the Jump Desktop model: **open Glide, see your computers, double-click one.** Letting
*this* computer be controlled is a separate, explicit choice: one switch, off until you turn it
on, like Jump Desktop Connect.

Decisions the owner already made:

- "Allow this computer to be controlled" is **off** until the user turns it on.
- When it is on, Glide starts at sign-in and this computer can be reached.
- Pairing and firewall setup live behind that switch, not in first-run setup.

## What a user sees today

### Windows

| What | Where in the code | What the user sees |
|---|---|---|
| Viewer, `glide-client.exe` | `windows/src/main.rs`, `windows/src/win/` | Window, tray icon, Connections window, Settings, setup dialog. Start menu entry **Glide Viewer**. |
| Host, `glide-host.exe` | `windows/src/bin/glide-host.rs`, `windows/src/host/` | A second tray icon, its own setup dialog ("Glide Host – Control this PC from a Mac"), firewall repair, Pair New Mac…. Start menu entry **Glide Host**. |
| Switching computers | `windows/src/win/connections.rs:5`, `:98` | The viewer **restarts itself** (`--after-setup`) to connect somewhere else. One session per process. |
| Console | Both exes are console-subsystem programs (no `windows_subsystem` attribute). `win/console.rs:30` and `bin/glide-host.rs:664` call `FreeConsole` after start | A console window flashes on every launch from Explorer, then disappears. |
| PowerShell | `win/setup.rs:694-760`: firewall checks run `powershell.exe -EncodedCommand`; repair elevates PowerShell with `runas`. `host/firewall.ps1`, `host/setup.rs` | `powershell.exe` shows up in Task Manager every time setup or the host checks the firewall (`win/setup/host.rs:25`, `check_at_startup`). The main install path is also `irm … install.ps1 \| iex` (`install.ps1`, 945 lines). |
| Sign-in | Viewer: HKCU Run value **Glide Viewer** (`setup.rs:14`, `signin.rs`). Host: Startup-folder shortcut **Glide Host.lnk** (`win/setup/host.rs:84`). MSI: HKLM Run values for both (`packaging/windows/wix/Glide.wxs:196-205`) | Two things start at sign-in, by two different mechanisms. |
| Firewall | Viewer listens on TCP 7420 for a Mac host that dials it; host listens on 7421 (`docs/WINDOWS_HOST.md` "Ports"). MSI adds rules for both (`Glide.wxs:177-190`) | Two rules, two prompts, and the 7420 one is only for reverse connect. |
| Starting the host from the viewer | `win/setup/host.rs:262-290` | "Start C:\…\glide-host.exe? Only continue if this is the Glide Host you installed…" |

### Mac

| What | Where | What the user sees |
|---|---|---|
| Host, `Glide Host.app` | `mac/Sources/glide-host`, LaunchAgent `packaging/macos/dev.brandino.glide.host.plist` | Menu-bar item, Setup window, Settings. |
| Viewer inside the host | `mac/Sources/glide-viewer`; launched as a **separate process** by **Control a Windows PC…** (`glide-host/StatusMenu.swift:208`, `:704`) | A second app appears in the Dock (`glide-viewer/main.swift:421` sets `.regular`), named after the binary. |
| Standalone viewer | `Glide Viewer.app` (`tools/make-viewer-app.sh`, `tools/release.sh mac-viewer`), its own zip and pkg, bundle id `dev.brandino.glide.viewer` | A third way to get the same viewer. |
| Homebrew | `packaging/homebrew/glide-host.rb.in`: cask **glide-host**, links `glide-host`, `glide-viewer`, `glide-setup` | Caveat: "run `glide-setup` after every upgrade". |
| Permissions | `glide-host/Setup.swift` | Screen Recording and Accessibility are asked for on first run, even by someone who only wants to control a PC. |

### Both

- Two directions, each with its own pairing, its own port and its own setup screen
  (`docs/WINDOWS_HOST.md` "Set up both directions").
- **Reverse connect** (`docs/PROTOCOL.md` §0): the Mac host also *dials* a Windows viewer that
  listens on 7420. The Mac's setup asks for "the PC's address" (`docs/INSTALL.md` Quick install),
  which is backwards from the user's point of view.
- The words "host" and "viewer" are everywhere in the UI. Users think "my Mac" and "my PC".

## 1. The user model

### One app, named "Glide"

| | Today | Proposed |
|---|---|---|
| Windows | `glide-client.exe` + `glide-host.exe`, two Start menu entries, two tray icons | **Glide** (`Glide.exe`), one Start menu entry, at most one tray icon |
| Mac | `Glide Host.app` (+ hidden `glide-viewer`) and `Glide Viewer.app` | **Glide** (`Glide.app`), one Dock icon, at most one menu-bar item |
| Words | host, viewer, pair a viewer, connect the PC | computer, this computer, connect, pair a device |

"Host" and "viewer" stay as protocol and code terms only (`docs/PROTOCOL.md` does not change).

### Main window: your computers

```
┌ Glide ───────────────────────────────────────────────────────────┐
│  [🔍 Search computers]                          [+ Add computer]  │
│                                                                  │
│  ★ FAVORITES                                                     │
│    🖥 Gaming PC        ● Online · Paired         Last used today  │
│                                                                  │
│  MY COMPUTERS                                                    │
│    💻 dino-mbp         ● Online · Paired         Yesterday        │
│    🖥 Office PC        ○ Offline · Paired        Nov 30           │
│                                                                  │
│  ON YOUR NETWORK                                     (Tailscale)  │
│    🖥 media-pc         ● Online · Not paired     [Add]            │
│                                                                  │
│  YOUR ORGANIZATION                          (only when signed in) │
│    …                                                             │
│ ──────────────────────────────────────────────────────────────── │
│  This computer: not shared.  [Turn on…]                          │
└──────────────────────────────────────────────────────────────────┘
```

- **Double-click or Enter connects.** Right-click: Connect, Edit…, Favorite, Test connection,
  Unpair…, Remove….
- **Status** per row: *Online* (Tailscale says so, or a TCP check of the port answered in the
  last 30 s, only while the window is visible), *Offline*, or nothing when unknown. *Paired* /
  *Not paired* comes from the pin store.
- **On your network** lists Tailscale peers that aren't saved yet (exists today:
  `glide-viewer/TailscaleCache.swift`, `windows/src/tailscale.rs`) and, in a later phase, LAN
  computers that advertise Glide over Bonjour/DNS-SD (`_glide._tcp`, only while their pairing
  window is open). **Add** saves it and starts pairing.
- **Your organization** is the Glide Cloud host list (`glide-viewer/CloudViewer.swift`,
  `windows/src/cloud/viewer.rs`), unchanged, shown only when managed.
- The footer always says what *this* computer is doing; clicking it opens Settings → This
  computer.
- Every computer is the same kind of row: Mac and PC. The `platform` check that hides
  Mac→Mac and PC→PC today (`windows/src/connections.rs:21`,
  `mac/Sources/GlideCore/ViewerConnections.swift:87`) is lifted once those pairs are tested
  (phase 5).

### Sessions

- Each session opens **in its own window**, titled with the computer's name. Several at once are
  allowed. (Tabs: not proposed; full-screen remote desktops rarely benefit and it costs a lot.)
- The main window stays where it is; it doesn't hide or restart.
- Closing a session window disconnects. The session shortcuts stay as they are
  (`docs/WINDOWS_HOST.md` "Session shortcuts", Windows viewer hotkeys).

### Settings → This computer

The only place that deals with being controlled.

```
┌ Settings ─ This computer ────────────────────────────────────────┐
│  Allow this computer to be controlled                    [ ON ]  │
│  Glide starts when you sign in while this is on.                 │
│                                                                  │
│  Status       ● Ready. Paired devices can connect.               │
│  Address      gaming-pc.tail1234.ts.net · 100.80.75.39 · 10.0.10.212 │
│  Port         7421                                     [Change]  │
│                                                                  │
│  Paired devices                                                  │
│    dino-mbp      paired Dec 12     [Remove]                       │
│  [Pair a new device…]                                            │
│                                                                  │
│  Checks                                                          │
│    ✓ Windows Firewall allows Glide on Private networks           │
│    ⚠ Glide can't see admin windows or the sign-in screen  [Why?] │
│  (Mac: ✓ Screen Recording  ✓ Accessibility  ✓ Starts at login)   │
└──────────────────────────────────────────────────────────────────┘
```

Other tabs: **General** (theme, start sessions full screen, prefer Tailscale), **Keyboard**
(Mac modifier mapping, shortcuts), **Advanced** (reverse connect, LAN-only/Tailscale-only
binding, logs folder, this computer's key fingerprint), **Organization** (Glide Cloud sign-in,
only when managed).

### Tray / menu-bar icon

One icon, and **only while the switch is on or a session is running.** With the switch off and
no window open, Glide is not running at all.

```
Glide
  ● Ready for connections            (or: "dino-mbp is connected")
  Disconnect dino-mbp                (only while someone is connected)
  ─────────
  Open Glide
  Gaming PC                          (up to 5 recent computers)
  dino-mbp
  ─────────
  ✓ Allow this computer to be controlled
  Pair a new device…
  Settings…
  Quit Glide
```

**Quit Glide** closes all of Glide, its windows and connections too. While something is connected it
asks once and says what ends (Quit / Cancel). The switch itself stays on.

### First run (2 screens)

1. **Welcome to Glide.** "Control your other computers. Your computers appear here once Glide is
   installed on them." If Tailscale is found: "Found 3 computers on your Tailscale network."
   [Continue]
2. **Do you want to control this computer from somewhere else?**
   [Not now] (default) · [Yes, set it up…] → the "Allow this computer" flow below.

Then the main window. No permissions, firewall prompts or addresses on first run.

Managed installs (Glide Cloud policy present) skip screen 2 and show the organization sign-in
instead; the switch follows policy (below).

## 2. Process architecture

### Requirements that shape it

- **No elevation, ever, for normal use.** The Windows host refuses to run elevated
  (`docs/WINDOWS_HOST.md` "Known limits"): an elevated host would let paired devices drive
  admin windows. Only the firewall change is elevated, once.
- **Hosting survives the window being closed** and starts at sign-in.
- **A crash in one session must not drop another**, and a crash in a viewer session must not end
  someone else's session on this computer.
- **UIPI / secure desktop / session 0:** a normal user process can't see UAC prompts, the lock
  screen, or elevated windows. Fixing that needs a SYSTEM service; out of scope here (open
  question 4). Whatever we build must not block adding one later.
- **GPU contention:** hosting (DXGI capture + Media Foundation encode) and viewing (MF decode +
  D3D11 present) can both run at once. They should be separately schedulable.

### Windows: one exe, three roles

One binary, `Glide.exe`, built with `#![windows_subsystem = "windows"]` (no console window,
ever; CLI flags that print keep working by attaching to the parent console with
`AttachConsole(ATTACH_PARENT_PROCESS)`).

| Process | Started by | Does | Lives |
|---|---|---|---|
| `Glide.exe` (**app**) | Start menu, HKCU Run (`--background`) when the switch is on | Main window, Settings, onboarding, tray icon, pairing prompts, firewall check. Single instance per user session (named mutex); a second launch brings the window forward. | Until Quit, or until the last window closes with the switch off |
| `Glide.exe --host-agent` | The app, when the switch is on | Today's `glide-host` core: listener on 7421, Noise responder, DXGI capture, MF encode, `SendInput`, Glide Cloud host hub. **No window, no tray, no dialogs.** | Until the switch is turned off or the user signs out. Restarted by the app if it exits (backoff 1 s → 60 s) |
| `Glide.exe --session <id>` | The app, on Connect | Today's viewer session: one connection, its window, D3D11/MF decode, input, clipboard, files, audio. | Until the session window closes |
| `Glide.exe --finish-update` | The app, when an update is ready; from a copy in `.update\run` | Exchanges the files, starts the new version, checks it, and goes back if it doesn't run ([UPDATES.md](UPDATES.md)). | A minute at most |

App ↔ agent and app ↔ session talk over a per-user named pipe
(`\\.\pipe\glide-<user SID>`, ACL: current user only, `PIPE_REJECT_REMOTE_CLIENTS`), carrying
small JSON messages: status, "pairing request: show this code", "user confirmed / declined",
"open pairing window", paired-device list changes, "session ended". The Mac host already has the
same shape (`mac/Sources/GlideCore/ControlSocket.swift`).

The app also asks each session how it is doing (`follow`); the session answers with
`session_state` (connecting, connected, paused) then and on every change, which is what the computer
list shows. **Cancel** there sends the session `quit`, and it closes its window as if you had.
Only sessions of the app's own version are asked: an older one, left open over an update, would
end the link at a message it doesn't know.

Why separate processes and not threads in one:

- **Reuses what works.** `glide-host`'s core and the viewer's session code run as they do today;
  the work is removing their own UI (tray, dialogs, console), not re-architecting them. The
  viewer's one-session-per-process design (`win/connections.rs` restarts to switch) becomes a
  feature instead of a restart.
- **Crash isolation.** A driver fault in capture or decode takes down one process; the app
  restarts the agent, other sessions keep going.
- **Priority.** The agent runs `ABOVE_NORMAL` only while streaming; sessions get MMCSS for
  presentation. Separate processes make that simple.
- **A future SYSTEM service** can replace `--host-agent` behind the same pipe without touching
  the app.

Task Manager groups all three under **Glide** (child processes of the windowed app, same
icon and file description). That reads as one app.

**Rejected:** the agent in-process with the app (simpler IPC, but a capture crash kills the
tray and every session), and sessions in-process (needs the viewer's global state —
`win/app.rs`, render queue, hotkeys — made per-window; large and risky for no user-visible gain).

**Firewall without PowerShell.** Check and repair through the `INetFwPolicy2` COM API in Rust
(the `windows` crate has it). Check runs unelevated (reading rules is allowed). Repair asks Windows
for its own firewall object elevated (the COM elevation moniker): **one UAC prompt** naming Windows
Firewall. (Until 0.9.1 it ran `Glide.exe --repair-firewall` elevated, which a program that can
write to a per-user install folder could have replaced, #129.) It applies the same narrow changes
`host/firewall.ps1` makes today (enable an allow rule for Glide.exe on TCP 7421, Private and
Domain; disable only the local TCP block rule Windows created for this exe; leave Public, UDP,
custom and policy rules alone). `host/firewall.ps1` and `powershell_path()` go away.

### Mac: one app, one process

`Glide.app`, one executable. Host and viewer code are already split cleanly
(`glide-host` vs `glide-viewer` targets over `GlideCore`); the two `main.swift` files merge into
one `NSApplicationDelegate`.

| Part | Runs in | Notes |
|---|---|---|
| Main window, Settings, onboarding | main process | |
| Viewer sessions | main process, one `NSWindow` each | VideoToolbox decode is light; Mac viewer code already holds a `ViewerSession` per connection (`glide-viewer/main.swift:122`). Lift the single-session field to a list. |
| Host | main process, started when the switch is on | Today's host stack (`Session.swift`, `VideoPipeline.swift`, …) unchanged. |
| Start at sign-in | the existing LaunchAgent via `SMAppService.agent` (`Setup.swift:9`), `KeepAlive` | Registered **only while the switch is on**. `KeepAlive` restarts the app (and hosting) after a crash. |

- **Activation policy** switches as today's Settings window does (`glide-host/Settings.swift:779`):
  `.regular` (Dock icon, ⌘Tab) while any window is open, `.accessory` (menu-bar only) when the
  switch is on and all windows are closed.
- **Permissions only when hosting is turned on.** Screen Recording and Accessibility are
  requested from the switch, never at launch. The viewer only needs Accessibility for
  system-shortcut capture during a session, and asks then (as today, optional).
- **Why not a login-item helper** (a second bundle for the host): TCC grants are per code
  identity, so a helper would need its own Screen Recording and Accessibility grants, shown in
  System Settings under a second name; that is the "multiple apps" problem again. A viewer crash
  taking down hosting is the trade-off; launchd restarts it within 5 s
  (`ThrottleInterval` in the plist), and viewing and hosting on the same Mac at the same time is
  rare.
- **Bundle id stays `dev.brandino.glide.host`** (open question 1). TCC grants, the PPPC profile
  (`packaging/mdm/glide-pppc.mobileconfig`), the login-items profile and the LaunchAgent label all
  key on it. Only the display name and the `.app` file name change.

### What each process needs, at a glance

| | Windows app | Windows agent | Windows session | Mac app |
|---|---|---|---|---|
| Elevation | no | no (refuses) | no | no |
| Firewall rule | no | TCP 7421 in | no | macOS asks on first listen (as today) |
| Screen capture / input injection | no | yes | no | only with the switch on |
| Starts at sign-in | when switch on | via app | no | when switch on |

## 3. Setup flows

### Add a computer (the common case)

1. Open Glide. Under **On your network**, the other computer is listed (Tailscale), with *Online
   · Not paired*.
2. Double-click it (or **Add**). If its address isn't listed: **+ Add computer**, type a name or
   address, **Test connection**, Save.
3. Glide connects. If the other computer isn't accepting new devices, the session window says:
   *"Gaming PC hasn't been told to expect you. On Gaming PC, open Glide → Settings → This
   computer → Pair a new device…, then click Try again."* [Try again]. (The pairing window has to be
   opened on the controlled computer: `docs/PROTOCOL.md` §2.4. This proposal keeps that.)
4. Both screens show the same 6 digits. Click **Codes match** on both.
5. The session opens. The row now says *Paired*; next time it's double-click and go.

### Allow this computer to be controlled

From onboarding screen 2, the footer link, the tray menu or Settings → This computer.

**Windows**

1. Turn on **Allow this computer to be controlled**.
2. Glide starts the agent and writes the HKCU Run value (`Glide`, `"…\Glide.exe" --background`).
3. Glide checks Windows Firewall. If the rule is missing or blocked: *"Windows Firewall will block
   other computers. Fix it? Windows will ask for permission once."* [Fix] → **one UAC prompt** →
   ✓. (MSI installs already have the rule and skip this.)
4. **Pair a new device…** opens the pairing window for 2 minutes and shows this computer's
   addresses: *"On your other computer, open Glide and double-click **Gaming PC**."*
5. A device connects → both screens show the code → **Codes match** → it's listed under Paired
   devices.

**Mac**

1. Turn on **Allow this computer to be controlled**.
2. Glide registers the LaunchAgent and starts hosting.
3. **Screen Recording**: "Glide needs to record the screen so the other computer can see it."
   [Open System Settings] → user flips the switch → macOS asks to quit and reopen; Glide reopens
   with the switch still on. (Today's drag helper, `PermissionDragHelper.swift`, stays.)
4. **Accessibility**: same pattern, for mouse and keyboard.
5. Steps 4–5 of Windows (pairing).

Turning the switch **off**: stop the agent/host, end any session on this computer (asks first
if one is running), remove the sign-in entry. Paired devices and the firewall rule stay, so
turning it back on is instant. "Remove all paired devices" is a separate button.

### Reverse connect (moved to Advanced)

The Mac host dialing a Windows viewer (`docs/PROTOCOL.md` §0, `host.json` `connect`, viewer
`accept_incoming`) solves a real case: a network where only one direction is allowed. It stays,
per computer, under Edit… → **Advanced → "This computer calls me"**, which:

- on the viewer side, listens on 7420 for that computer only while the main window or tray is up,
  and offers the 7420 firewall rule then. A call asks before it opens anything (a notification,
  "<computer> wants to connect"; a click opens the window), unless the computer's **Open
  automatically when this computer calls** is on;
- on the host side, appears as **Settings → This computer → Advanced → Also call these devices**.

Default off. New users never see port 7420. Glide 0.8.1 turns it off once for saved computers
with an address that had it on by 0.7's default (0.8.0 kept that default and opened a window at
every call).

### What disappears

| Today | After |
|---|---|
| Two Windows programs, two tray icons, two Start menu entries (`Glide.wxs:157-164`) | `Glide.exe`, one icon only while needed, one Start menu entry **Glide** |
| Console flash on launch (`FreeConsole` after start) | Windows-subsystem binary; no console |
| PowerShell for firewall check/repair (`win/setup.rs:694`, `host/firewall.ps1`) | COM API, one UAC prompt for Windows' own firewall object |
| `install.ps1` as the first thing in `docs/INSTALL.md` | MSI (per-user or per-machine) and a download page; `install.ps1` kept for scripted installs, not advertised first |
| Setup dialogs asking for "the Mac's address" (`win/setup.rs`, Mac `Setup.swift` "Connect the PC") | Computer list + Add computer |
| "Start C:\…\glide-host.exe? Only continue if…" (`win/setup/host.rs:274`) | Gone; the app starts its own agent |
| Viewer restart to switch computers (`win/connections.rs:98`) | New session process; main window stays |
| `Glide Viewer.app`, its zip and pkg; `glide-viewer` launched from the host menu | Gone; `Glide.app` does both |
| Homebrew `glide-setup` after every upgrade | Cask `glide`; the app re-registers its own LaunchAgent on launch |
| Permissions on first run for viewer-only users | Only when the switch is turned on |
| Reverse connect and port 7420 as part of default setup | Advanced, per computer |

## 4. Migration

Principle: **an update never unpairs anything and never turns hosting on or off by itself.**
The switch's initial state comes from what the user had running.

### Config files

Files stay where they are and keep their names and formats; the merged app reads both sides.

| Platform | Viewer side | Host side | Initial switch state after update |
|---|---|---|---|
| Windows | `%APPDATA%\Glide\config.json` (`connections`, `pinned_hosts`), `identity.dpapi`, `cloud-viewer.dpapi` | `%APPDATA%\Glide\host.json` (`pairedViewers`, `port`), `host-identity.dpapi`, `cloud-host.dpapi` | **On** if a `Glide Host.lnk` Startup shortcut, a HKLM/HKCU Run value for `glide-host.exe`, or a running `glide-host.exe` existed; else off |
| Mac | `~/Library/Application Support/Glide/viewer.json`, `viewer-key`, `cloud-viewer.json` | same folder `host.json`, `host-key`, `cloud-host.json` | **On** if the LaunchAgent or the app's login item was registered (`Instance.loginItem`), else off |

- New key `"allowControl": true|false` in `host.json` records the switch. Absent = derive as
  above, once, then write it.
- **Identity keys stay separate.** The host key and the viewer key are different keys today
  (`host-key`/`viewer-key`, `host-identity.dpapi`/`identity.dpapi`) and every pin on every other
  machine refers to one of them. Merging them would unpair everything. Keep both; Settings shows
  "this computer's key" as the host key and the viewer key under Advanced.
- **Pins** keep their keys: Windows `pinned_hosts` is keyed by `host:port` or `listen:PORT`
  (`docs/PROTOCOL.md` §2.3); Mac `pinnedHosts` by display target. No rewrite. A `listen:7420` pin
  becomes a saved computer with "This computer calls me" on.
- **Windows viewer's single `host` / `accept_incoming`**: already mirrored into `connections`
  (`config.rs:131`); the active one becomes a favorite.
- **Mac host `connect`** (dial the PC): becomes an "Also call these devices" entry.

### Shortcuts, sign-in entries, services

| Item | Today | After update |
|---|---|---|
| Windows Start menu | `Glide Viewer.lnk`, `Glide Host.lnk` | `Glide.lnk` only; old ones removed if they point into the install folder |
| Windows sign-in (per user) | HKCU Run `Glide Viewer`; Startup `Glide Host.lnk` | HKCU Run `Glide` (only if the switch is on); old entries removed when they point at our install (same rule as `signin.rs` migration today) |
| Windows sign-in (MSI) | HKLM Run `Glide Viewer`, `Glide Host` (`Glide.wxs:196-205`) | HKLM Run `Glide` = `"…\Glide.exe" --background`, honoring the per-user switch (the app exits at once if the switch is off and nothing else is open) |
| Windows exes | `glide-client.exe`, `glide-host.exe` | `Glide.exe`. For one release, `glide-client.exe` and `glide-host.exe` ship as tiny forwarders (start `Glide.exe` with the matching mode, pass CLI flags through) so old shortcuts and scripts don't break |
| Mac app | `/Applications/Glide Host.app` | `/Applications/Glide.app` (same bundle id). The updater renames in place; `Glide Viewer.app` is moved to the Trash after asking |
| Mac LaunchAgent | `dev.brandino.glide.host`, path `…/Glide Host.app/…` (`packaging/macos/dev.brandino.glide.host.plist`) | Same label, new path; registered only while the switch is on |
| Homebrew | cask `glide-host` (links `glide-host`, `glide-viewer`, `glide-setup`) | cask `glide`; `glide-host` cask becomes a deprecated alias that depends on `glide` for two releases. CLI links: `glide` (with subcommands), old names kept as symlinks for one release |
| Mac pkg | `Glide-Host-*.pkg`, `Glide-Viewer-*.pkg` | `Glide-*.pkg`; postinstall removes `Glide Viewer.app` and the old agent path |

### Firewall rules (Windows)

- Existing rules name `glide-client.exe` (7420) and `glide-host.exe` (7421)
  (`Glide.wxs:177-190`, install.ps1). They don't match `Glide.exe`.
- MSI upgrade: remove the old components, add **one** rule for `Glide.exe` on TCP 7421 (Private,
  Domain). The 7420 rule is added only when the admin sets `REVERSECONNECT=1`.
- Per-user install: on first run with the switch on, the check finds no rule for `Glide.exe` and
  offers the one-prompt repair. The same elevated step deletes the old `glide-client.exe` /
  `glide-host.exe` rules **only if** they point into Glide's install folder.

### Managed (Glide Cloud) policies

- Registry `HKLM\SOFTWARE\Policies\Glide` and `HKCU\…` values (`CloudURL`, `EnrollmentToken`,
  `DeviceName`, `Tags`, `DisableLANMode`, `packaging/windows/admx/Glide.admx`) and the Mac
  preference domain `dev.brandino.glide` (`docs/ENTERPRISE.md` §11) are unchanged.
- Enrollment state (`cloud-host.*`, `cloud-viewer.*`) is unchanged; the agent enrolls as the host
  did, the app signs in as the viewer did.
- **New policy values** (ADMX + Mac profile keys), all optional:
  - `AllowControl` (DWORD/bool): 1 = switch forced on and greyed out; 0 = forced off.
  - Local pairing and LAN listening stay under the org settings `allow_local_pairing` and
    `lan_mode` (`docs/ENTERPRISE.md` §7) and `DisableLANMode`; with `lan_mode` off the switch
    still means "accept managed sessions", and Pair a new device… is disabled, as today.
- The MSI property `HOSTAUTOSTART=1` (`Glide.wxs:116-149`) now means "switch on for every user"
  (HKLM Run `Glide --background`, `allowControl` default on). Without it, managed or not, the
  switch starts off, per the owner's decision; an admin who wants PCs reachable sets
  `HOSTAUTOSTART=1` or the `AllowControl` policy.

### Uninstall

- MSI: removes `Glide.exe`, its shortcut, Run value and firewall rule; leaves `%APPDATA%\Glide`
  (as today). Per-user install: Settings → Advanced → **Uninstall Glide…**, plus an
  Apps & features entry (HKCU Uninstall key) that runs `Glide.exe --uninstall`.
- Mac: `packaging/macos/uninstall.sh` updated for the new app path; the app's Settings gets
  **Uninstall Glide…** (unregister agent, move app to Trash, optional "also delete settings and
  pairings").

## 5. Phased plan

Each phase is one or a few PRs and ends in a release that works on its own. "Real hardware" =
dino-mbp (Mac) and the gaming PC (Windows 11), over Tailscale and LAN.

### Phase 0: stop the obvious noise (0.7.x)

- PR: Windows binaries get `windows_subsystem = "windows"` + `AttachConsole` for CLI output.
- PR: Firewall check/repair via `INetFwPolicy2` COM; delete `host/firewall.ps1` and the
  PowerShell calls.

Real hardware: launch both Windows exes from Start, Startup and Explorer: no console, no
`powershell.exe` in Task Manager; firewall repair on the gaming PC with exactly one UAC prompt;
pairing and a session in both directions still work.

### Phase 1: Windows, one exe (0.8.0)

- PR: `Glide.exe` with `--host-agent` and `--session` modes; app process owns the tray and the
  computer list (the Connections window grown into the main window). Pipe protocol, agent
  supervisor. Sessions as child processes (no more restart to switch).
- PR: Settings → This computer (switch, status, paired devices, pairing, firewall check).
  Pairing prompts shown by the app on behalf of the agent.
- PR: Migration (switch state, sign-in entries, shortcuts), forwarder exes, MSI changes (one
  component, one shortcut, one Run value, firewall rule for `Glide.exe`, `AllowControl` policy).

Real hardware: upgrade the gaming PC from 0.7.x by MSI **and** by the per-user path; check that
the Mac stays paired without re-pairing; switch on/off; reboot with switch on (agent up before
anyone opens Glide, one tray icon); kill the agent in Task Manager during a session (it comes
back, the Mac reconnects); two sessions at once from the PC to two Macs if available; managed
test enrollment (`docs/ENTERPRISE.md`) still enrolls and accepts a relayed session.

### Phase 2: computer list everywhere (0.8.x)

- PR: Main window on both platforms: sections, status dots (Tailscale state + TCP check), search,
  favorites, footer "This computer". The not-paired guidance text in the session window.
- PR: Onboarding (2 screens).
- PR: Reverse connect moved to per-computer Advanced; default off; 7420 rule only on demand.

Real hardware: fresh user profile on Windows and a fresh macOS user: onboarding → add the other
computer from the Tailscale list → pair → connect, without reading docs. Time it. An existing
reverse-connect setup (Mac dials PC) keeps working after the update.

### Phase 3: Mac, one app (0.9.0)

Status: implemented on `feat/mac-one-app` (one app delegate, the switch and its migration,
packaging). Not yet: the two first-run screens, an MDM `AllowControl` policy, and cask `glide`
(the `glide-host` token now installs `Glide.app`).

- PR: Merge `glide-host` and `glide-viewer` mains into one app delegate; multiple viewer
  session windows; activation-policy switching.
- PR: Switch-driven LaunchAgent registration and permission prompts; onboarding.
- PR: Packaging: `Glide.app`, `Glide-*.zip/.dmg/.pkg`, cask `glide` (+ deprecated `glide-host`),
  `Glide Viewer.app` retired, `uninstall.sh`, release notes table in `tools/release.sh`.

Real hardware: upgrade dino-mbp from 0.8.x by DMG, by cask and by pkg; Screen Recording and
Accessibility **not** asked again (same bundle id, same signing identity); switch survives
reboot; viewer-only Mac (new user, switch off) never sees a permission prompt; PPPC +
login-items profiles still apply (MDM test device if available).

### Phase 4: docs and installers (0.9.x)

- `docs/INSTALL.md` rewritten around "Download Glide → open it". `install.ps1` / `install.sh`
  kept for scripted installs, moved to `docs/DEPLOYMENT.md`.
- `docs/WINDOWS_HOST.md` merged into a single "Using Glide" page; `docs/TAILSCALE.md` updated for
  one port per platform.
- Forwarder exes and `glide-host` cask alias removed.

### Phase 5: later

- Bonjour/DNS-SD advertising and discovery on LAN (only while the pairing window is open; off
  under `DisableLANMode`).
- Mac→Mac and PC→PC once tested (lift the `platform` check).
- Optional Windows SYSTEM service for UAC prompts and the sign-in screen (open question 4).

## Risks

| Risk | Mitigation |
|---|---|
| Lost pairings on upgrade | Files and identity keys untouched; migration only adds keys. A pairing-survives-upgrade check is part of every phase's hardware test. |
| Mac permissions re-requested | Keep bundle id and signing identity; test the upgrade on dino-mbp before release. Ad-hoc builds lose grants anyway (as today). |
| Windows firewall rules orphaned or duplicated | Remove old rules only when they point into our install folder; MSI handles its own. |
| Pipe exposes the agent to other local users | Per-user SID in the name, DACL current user only, reject remote clients, same message validation as the Mac control socket. |
| Agent and session compete for the GPU | Separate processes, priority only while streaming; measure with `docs/LATENCY.md` tooling in phase 1. |
| Three processes look like "multiple apps" again | One window, one icon, one Start menu entry; child processes grouped under Glide in Task Manager. Acceptable; Jump Desktop Connect does the same. |
| Scope creep | Each phase ships alone; phase 0 alone answers "I see PowerShell" and the console flash. |

## Open questions (with recommendations)

1. **Mac bundle id: keep `dev.brandino.glide.host` or move to a new one?**
   *Recommend keep.* A new id re-asks Screen Recording and Accessibility on every Mac and breaks
   PPPC and login-item profiles; `dev.brandino.glide` is already the managed-preferences domain.
   Only the display name changes.
2. **Windows: agent as a child process (proposed) or a thread in the app?**
   *Recommend child process.* Crash isolation, reuse of today's `glide-host` core, and a clean
   seam for a future SYSTEM service. The cost is a small pipe protocol.
3. **Keep the two default ports (Mac 7420, Windows 7421)?**
   *Recommend keep.* Saved connections and pins include the port (`host:port`); changing it
   breaks existing pairings for no user-visible gain. Users never see ports in the new UI.
4. **Windows SYSTEM service for UAC prompts and the lock screen: in scope?**
   *Recommend not now.* It changes the security story (a SYSTEM process injecting input) and the
   install (always admin). Design the agent seam so it can be added; revisit after phase 3.
5. **Reverse connect: keep (Advanced, per computer) or remove?**
   *Recommend keep in Advanced.* It covers one-way networks (`docs/PROTOCOL.md` §0) and costs
   little once it's off by default; remove later if nobody turns it on.
6. **Pairing: keep "open pairing on the controlled computer first", or let the controlled
   computer prompt when an unknown device knocks?**
   *Recommend keep.* It's the property §2.4 is built on (no unsolicited prompts, contention rules,
   rate limiting). The session window explains what to do instead.
