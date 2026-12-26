# Using Glide with Tailscale

Glide has **Tailscale-native, Tailscale-first** support on macOS, Windows and Linux with **zero hard dependency**:

- When Tailscale is installed and signed in, Glide discovers your tailnet address (MagicDNS name and `100.x` IP) and the Macs, Windows PCs and Linux computers in your tailnet. A connection to a peer's tailnet name tries that peer's Tailscale IP first and falls back to the address you gave.
- When Tailscale is not installed or logged out, Glide degrades cleanly to normal LAN / manual addresses with no errors or prompts.
- Glide's end-to-end **Noise XX + pinned-key trust model** is never weakened on Tailscale.

## How detection works

Glide runs the local Tailscale CLI (`tailscale status --json`) with a 2.5 s timeout (the process is killed after that, and its output is capped at 4 MB) and parses your local node and peers. It only runs a CLI from a system location:

| Platform | Trusted paths (release builds, in order) |
|---|---|
| **macOS** | `/Applications/Tailscale.app/Contents/MacOS/Tailscale`, `/usr/local/bin/tailscale`. The resolved file and every folder above it must be owned by root and writable by no one else (only `/Applications` itself may be admin-group writable); Glide runs the resolved path. |
| **Windows** | `%ProgramFiles%\Tailscale\tailscale.exe`, `%ProgramW6432%\Tailscale\tailscale.exe` |
| **Linux** | `/usr/bin/tailscale` (where the distributions' and Tailscale's own packages put it), `/usr/local/bin/tailscale` |

`GLIDE_TAILSCALE_CLI`, Homebrew (`/opt/homebrew/bin`), `%LOCALAPPDATA%` and `PATH` are also searched, first the override, in debug builds and by the CLI listings you type (`--tailscale`, `--tailscale-status`, the host console's `tailscale`). They are not used by the apps in release builds: Glide on the Mac runs the CLI every minute with its screen-recording and input permissions, which a user-replaceable binary would inherit.

No extra background daemon, login, or third-party SDK is required. Probes never run on a UI thread. On Windows they run with `CREATE_NO_WINDOW` so no console flashes. Glide on the Mac re-checks every 60 seconds while it allows control, so a Tailscale that starts or signs in after Glide (common at login) is picked up without a restart; the computer lists re-check while open.

### Which names count as a tailnet peer

A target is treated as a Tailscale peer only when it is one of the peer's **Tailscale IPs**, its **full MagicDNS name** (`studio-mac.tail12345.ts.net`), or its **bare label** (`studio-mac`) when that peer's MagicDNS name ends in *your* tailnet's suffix. A node's self-chosen `HostName`, `.local` names, LAN addresses and the peer's current endpoint (`CurAddr`) never match, so a shared-in node can't claim one of your machines' names. Lists show the MagicDNS label.

### How dialing works

Glide dials at most two addresses: the online peer's Tailscale IPv4 (only when the target names a peer as above and Tailscale-first is on), then the target exactly as you gave it. (A target without a port that isn't paired yet is tried on the ports of all three systems at once, at either address.) The Tailscale address gets a few seconds (3 s on Windows, 4 s on the Mac); any failure there before the other side gives a verdict (no answer, a handshake error, a different host key) falls through to the target, and only the target's own result is reported. A verdict that comes back over the Tailscale address is final: an AuthResult (unknown viewer, pairing closed, busy), or a pairing that reached the code prompt and was declined, cancelled or timed out. Both addresses lead to the same machine, so redialing the target would only show a second prompt and spend another of its failed-attempt slots (§2.5 in [PROTOCOL.md](PROTOCOL.md)). So "host key changed" is only ever raised for the address the key was pinned to. A Tailscale address that connected but failed before authenticating is skipped for the rest of that session. Name lookups are bounded by the dial timeout.

## Mac Host ↔ Windows Viewer (TCP 7420)

### Mac host (`Glide.app` with *Allow this computer to be controlled* on / `glide-host`)

- **Settings & menu bar:** When Tailscale is running, Settings → This Computer and the menu bar show this Mac's **MagicDNS name** (e.g. `studio-mac.tail12345.ts.net`) and **Tailscale IPv4** (`100.x.y.z`) first, with LAN IPs shown as secondary fallback. Click the Tailscale address in the menu bar to copy it.
- **Quick-fill:** In **Set Up Glide**, online Windows and Linux computers in your tailnet appear as one-click buttons to fill the address for reverse connect.
- **Tailscale-first dialing:** When the Mac dials the Windows viewer (reverse connect) by a tailnet name, it tries that peer's Tailscale IP first and falls back to the configured address (see *How dialing works*).
- **Settings (Advanced tab):**
  - **Prefer Tailscale addresses** (`host.json`: `"tailscale": { "preferTailscale": true }`, default `true`)
  - **Listen on Tailscale only** (`host.json`: `"tailscale": { "bindOnly": true }`, default `false`) — binds the host listener exclusively to this Mac's Tailscale IPv4 (else IPv6) and refuses non-Tailscale inbound peers. Fails closed: while Tailscale is not running nothing listens. The bind address is checked on every probe, and the listener is rebuilt when Tailscale comes up, its address changes, or the listener fails. Takes effect on restart.
- **CLI flags:**
  ```sh
  glide-host --tailscale-status    # print Tailscale status and the computers found, then exit
  glide-host --tailscale-only      # listen only on this Mac's Tailscale IP
  glide-host --no-tailscale        # disable Tailscale-first preference for this run
  ```

### Windows viewer (`glide-client.exe`)

- **Computer list:** Has a **Tailscale** group listing the Macs, Windows PCs and Linux computers in your tailnet, showing the system, MagicDNS name, Tailscale IP, online/offline status, direct vs. DERP relay path, and whether each is already paired. Select a peer and click **Connect** to save and connect in one step.
- **Setup dialog:** Displays **This PC's address** with your Tailscale MagicDNS name and IP first and LAN IP second. **Test** checks the address exactly as typed.
- **Tailscale-first dialing with fallback:** By default (`"prefer_tailscale": true` in `config.json`), dialing a computer by its tailnet name tries its Tailscale IP first and falls back to the name (see *How dialing works*). The saved address and its key pin are never rewritten.
- **CLI flags:**
  ```powershell
  glide-client.exe --tailscale                   # print Tailscale status and the computers found, then exit
  glide-client.exe studio-mac                    # a tailnet label works when MagicDNS resolves it
  glide-client.exe --tailscale studio-mac        # Tailscale-first for this run even if turned off in config
  glide-client.exe --no-tailscale 192.168.1.20   # no Tailscale lookup for this run
  ```

## Windows Host ↔ Mac Viewer (TCP 7421)

### Windows host (`glide-host.exe`)

- **Startup logs, tray & console:** Shows this PC's Tailscale MagicDNS name and IP first (`Tailscale: gaming-pc.tail12345.ts.net:7421 (100.x.y.z) · LAN: 192.168.1.20:7421`). The tray menu shows the Tailscale address; the console supports `status` and `tailscale` (or `peers`).
- **Config (`host.json`):**
  ```json
  {
    "preferTailscale": true,
    "tailscaleOnly": false
  }
  ```
- **CLI flags:**
  ```powershell
  glide-host.exe --tailscale-status    # print Tailscale status and the computers found, then exit
  glide-host.exe --tailscale-only      # bind only to this PC's Tailscale IPv4 (else IPv6); fails closed while it isn't running
  glide-host.exe --no-tailscale        # disable Tailscale-first display preference for this run
  ```

### Mac viewer (`Glide.app` / `glide-viewer`)

- **Computer list:** Displays a **Tailscale** section with the Macs, Windows PCs and Linux computers in your tailnet, showing online/offline state, direct vs. DERP relay indicator, MagicDNS + IP, and pairing status. Double-click or click **Connect** to connect immediately, or right-click to **Save to Connections…**, **Copy Address**, **Unpair…**, or **Refresh Tailscale**.
- **Settings (General tab):** Toggle **Prefer Tailscale when connecting** (`viewer.json`: `"preferTailscale": true`, default `true`).
- **CLI flags:**
  ```sh
  glide-viewer --tailscale                  # print Tailscale status and the computers found, then exit
  glide-viewer gaming-pc                    # a tailnet label works when MagicDNS resolves it
  glide-viewer --tailscale gaming-pc        # Tailscale-first for this run even if turned off in Settings
  glide-viewer --no-tailscale 192.168.1.50  # no Tailscale lookup for this run
  ```

## Direct vs. DERP relay performance

Tailscale establishes a direct encrypted WireGuard peer-to-peer path whenever NAT traversal succeeds (`direct`), giving near-LAN latency and full bitrate for 60–120 Hz HEVC streaming. When strict firewalls force traffic through a Tailscale DERP relay (`relay (<region>)`), latency is higher and bandwidth is lower — Glide shows the `direct` or `relay (<region>)` indicator in `--tailscale` output and the computer list so you can tell at a glance.

## Security & managed mode

- **End-to-end encryption & key pinning unchanged:** Even over Tailscale, every session still performs the full **Noise XX** handshake and **ChaCha20-Poly1305** record encryption (`docs/PROTOCOL.md` §1–2). Glide never auto-trusts unpinned keys just because a peer is on your tailnet; first-time connections always require confirming the 6-digit pairing code on both screens.
- **Stable pin keys:** The key is pinned to the address you typed or saved; nothing rewrites it (including `--forget`). The Tailscale address tried first is never pinned, and a failure on it never reports "host key changed".
- **Enterprise / managed mode (`docs/ENTERPRISE.md`):** When an organization disables LAN mode (`lan_mode: false` or `DisableLANMode = 1`), Tailscale is treated as a direct non-cloud transport: hosts do not listen on Tailscale (even with `--tailscale-only`), viewers do not dial or display Tailscale peers, no Tailscale probe runs, the Tailscale settings and setup hints are hidden, and the Tailscale CLI listings say LAN mode is off. Only approved Glide Cloud relayed sessions are allowed.

## Troubleshooting

- **Tailscale not detected:** Verify `tailscale status --json` works in a terminal. The apps only use Tailscale from its standard install location (see the table above); a Homebrew or other install is seen by `--tailscale` listings but not by the apps in release builds.
- **`--tailscale-only` host not listening:** Tailscale must be running and signed in (fail-closed by design). `glide-host.exe` logs the reason and tries again every minute (the same check follows a changed Tailscale address, and stops listening when Tailscale stops); Glide on the Mac shows the reason in its menu and starts listening once Tailscale is up.
- **Connecting shows `relay (…)` instead of `direct`:** Check `tailscale ping <peer>` and ensure UDP port 41641 (or UPnP/NAT-PMP) is permitted between networks for direct WireGuard paths.
- **Windows Firewall:** If the Mac connects to this PC over Tailscale (the Mac host reverse-dialing the viewer, or a Mac controlling `glide-host.exe`), Windows Firewall must allow `glide-client.exe` on port 7420 (or `glide-host.exe` on port 7421) on the Tailscale adapter's network profile. The rules Glide adds cover Private and Domain networks only, but Windows often puts the Tailscale adapter in the **Public** profile (an "Unidentified network"), and then Tailscale-first connections are refused. Glide doesn't open Public networks in general. Fix it one of two ways:
  - `install.ps1` notices a Public Tailscale adapter and offers an extra rule, `Glide Viewer (Tailscale)` / `Glide Host (Tailscale)`. It covers the Public profile but applies only on that adapter (`-InterfaceAlias`) and only to tailnet addresses (`100.64.0.0/10`, `fd7a:115c:a1e0::/48`, or just the Mac's Tailscale address if you give one). If you rename the adapter, run it again.
  - Or mark the Tailscale network Private, as administrator: `Set-NetConnectionProfile -InterfaceAlias Tailscale -NetworkCategory Private`. The Private rules then apply on that adapter too.
