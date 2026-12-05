# Using Glide with Tailscale

Glide has **Tailscale-native, Tailscale-first** support on both macOS and Windows with **zero hard dependency**:

- When Tailscale is installed and signed in, Glide automatically discovers your tailnet address (MagicDNS name and `100.x` IP) and your macOS/Windows peers, prefers Tailscale addresses over LAN, and falls back to LAN seamlessly if Tailscale is offline or unreachable.
- When Tailscale is not installed or logged out, Glide degrades cleanly to normal LAN / manual addresses with no errors or prompts.
- Glide's end-to-end **Noise XX + pinned-key trust model** is never weakened on Tailscale.

## How detection works

Glide queries the local Tailscale CLI (`tailscale status --json`) with a short timeout and parses your local node and peers:

| Platform | Paths checked (in order) |
|---|---|
| **macOS** | `GLIDE_TAILSCALE_CLI`, `/Applications/Tailscale.app/Contents/MacOS/Tailscale`, `/opt/homebrew/bin/tailscale`, `/usr/local/bin/tailscale`, `/usr/bin/tailscale`, `PATH` |
| **Windows** | `GLIDE_TAILSCALE_CLI`, `%ProgramFiles%\Tailscale\tailscale.exe`, `%ProgramW6432%\Tailscale\tailscale.exe`, `%ProgramFiles(x86)%\Tailscale\tailscale.exe`, `%LOCALAPPDATA%\Tailscale\tailscale.exe`, `PATH` |

No extra background daemon, login, or third-party SDK is required. On Windows, CLI probes run with `CREATE_NO_WINDOW` so no console flashes. Glide Host on the Mac re-checks every 60 seconds, so a Tailscale that starts or signs in after Glide Host (common at login) is picked up without a restart; the Connections windows re-check while open.

## Mac Host ↔ Windows Viewer (TCP 7420)

### Mac host (`Glide Host.app` / `glide-host`)

- **Setup & menu bar:** When Tailscale is running, the setup window and menu bar show this Mac's **MagicDNS name** (e.g. `studio-mac.tail12345.ts.net`) and **Tailscale IPv4** (`100.x.y.z`) first, with LAN IPs shown as secondary fallback. Click the Tailscale address in the menu bar to copy it.
- **Quick-fill Windows peers:** In **Set Up Glide Host**, online Windows peers on your tailnet appear as one-click buttons to fill the reverse-dial PC address.
- **Tailscale-first dialing:** When the Mac dials the Windows viewer (reverse connect), it resolves matching Tailscale peers first and falls back to the configured LAN address if Tailscale fails.
- **Settings (Connection tab):**
  - **Prefer Tailscale addresses** (`host.json`: `"tailscale": { "preferTailscale": true }`, default `true`)
  - **Listen on Tailscale only** (`host.json`: `"tailscale": { "bindOnly": true }`, default `false`) — binds the host listener exclusively to this Mac's Tailscale IP and refuses non-Tailscale inbound peers. Fails closed: while Tailscale is not running nothing listens, and the listener starts once Tailscale comes up. Takes effect on restart.
- **CLI flags:**
  ```sh
  glide-host --tailscale-status    # print Tailscale status and discovered Windows peers, then exit
  glide-host --tailscale-only      # listen only on this Mac's Tailscale IP
  glide-host --no-tailscale        # disable Tailscale-first preference for this run
  ```

### Windows viewer (`glide-client.exe`)

- **Connections window:** Opens with a **Tailscale** group listing discovered macOS peers on your tailnet, showing MagicDNS name, Tailscale IP, online/offline status, direct vs. DERP relay path, and whether each Mac is already paired. Select a peer and click **Connect** to save and connect in one step.
- **Setup dialog:** Displays **This PC's address** with your Tailscale MagicDNS name and IP first and LAN IP second; the **Test** button resolves Tailscale peer names automatically.
- **Tailscale-first dialing with LAN fallback:** By default (`"prefer_tailscale": true` in `config.json`), dialing a Mac (by MagicDNS name, short Tailscale hostname, `.local` hostname, or LAN IP matching a peer's active Tailscale endpoint) tries Tailscale first and falls back seamlessly to the configured address.
- **CLI flags:**
  ```powershell
  glide-client.exe --tailscale                   # print Tailscale status and discovered Mac peers, then exit
  glide-client.exe studio-mac                    # resolve short Tailscale name (or MagicDNS) automatically
  glide-client.exe --tailscale studio-mac        # force Tailscale-first resolution for this run
  glide-client.exe --no-tailscale 192.168.1.20   # bypass Tailscale resolution for this run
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
  glide-host.exe --tailscale-status    # print Tailscale status and discovered Mac peers, then exit
  glide-host.exe --tailscale-only      # bind only to this PC's Tailscale IPv4/IPv6 addresses (fails closed if not running)
  glide-host.exe --no-tailscale        # disable Tailscale-first display preference for this run
  ```

### Mac viewer (`glide-viewer`)

- **Connections window:** Displays a **Tailscale** section with discovered Windows peers, showing online/offline state, direct vs. DERP relay indicator, MagicDNS + IP, and pairing status. Double-click or click **Connect** to connect immediately, or right-click to **Save to Connections…**, **Copy Address**, **Unpair…**, or **Refresh Tailscale**.
- **Settings:** Toggle **Prefer Tailscale when connecting** (`viewer.json`: `"preferTailscale": true`, default `true`).
- **CLI flags:**
  ```sh
  glide-viewer --tailscale                  # print Tailscale status and discovered Windows peers, then exit
  glide-viewer gaming-pc                    # resolve Windows peer on Tailscale (defaults to port 7421)
  glide-viewer --tailscale gaming-pc        # force Tailscale-first resolution
  glide-viewer --no-tailscale 192.168.1.50  # connect directly without Tailscale resolution
  ```

## Direct vs. DERP relay performance

Tailscale establishes a direct encrypted WireGuard peer-to-peer path whenever NAT traversal succeeds (`direct`), giving near-LAN latency and full bitrate for 60–120 Hz HEVC streaming. When strict firewalls force traffic through a Tailscale DERP relay (`relay (<region>)`), latency is higher and bandwidth is lower — Glide shows the `direct` or `relay (<region>)` indicator in `--tailscale` output and the Connections window so you can tell at a glance.

## Security & managed mode

- **End-to-end encryption & key pinning unchanged:** Even over Tailscale, every session still performs the full **Noise XX** handshake and **ChaCha20-Poly1305** record encryption (`docs/PROTOCOL.md` §1–2). Glide never auto-trusts unpinned keys just because a peer is on your tailnet; first-time connections always require confirming the 6-digit pairing code on both screens.
- **Stable pin keys:** Short Tailscale hostnames (e.g. `studio-mac`) resolve to their canonical MagicDNS name (or Tailscale IP if MagicDNS is disabled) before key pinning, and Tailscale-first dial fallback never changes the pinned target key silently.
- **Enterprise / managed mode (`docs/ENTERPRISE.md`):** When an organization disables LAN mode (`lan_mode: false` or `DisableLANMode = 1`), Tailscale is treated as a direct non-cloud transport: hosts do not listen on Tailscale (even with `--tailscale-only`), viewers do not dial or display Tailscale peers, and only approved Glide Cloud relayed sessions are allowed.

## Troubleshooting

- **Tailscale not detected:** Verify `tailscale status --json` works in a terminal, or set `GLIDE_TAILSCALE_CLI=/path/to/tailscale` if installed in a non-standard location.
- **`--tailscale-only` host not listening:** Tailscale must be running and signed in (fail-closed by design). `glide-host.exe` exits at startup with the reason (unless it is managed with LAN mode off, where it keeps serving Glide Cloud sessions); Glide Host on the Mac shows the reason in its menu and starts listening once Tailscale is up.
- **Connecting shows `relay (…)` instead of `direct`:** Check `tailscale ping <peer>` and ensure UDP port 41641 (or UPnP/NAT-PMP) is permitted between networks for direct WireGuard paths.
- **Windows Firewall:** If the Mac host reverse-dials the Windows viewer over Tailscale, make sure Windows Firewall allows `glide-client.exe` on port 7420 (or `glide-host.exe` on port 7421) on the Tailscale network profile.
