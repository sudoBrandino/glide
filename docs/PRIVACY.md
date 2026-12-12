# Privacy policy

Glide is a remote desktop. Its job is to send your screen, sound, keyboard, mouse, clipboard and
files from one of your computers to another. This page says what it sends, where, and how to stop
it. It describes what the code in this repository does; if the two ever disagree, the code is
wrong and that is a bug: please report it ([SECURITY.md](../SECURITY.md)).

**In short:** this program will not transfer any information to other networked systems unless
specifically requested by the user or the person installing or operating it. In normal use Glide
talks only to the computers you pair it with. The one exception is
[managed mode](#managed-mode-glide-cloud), which only an organization's administrator can turn on.

Glide has no telemetry, analytics, crash reporting, advertising or automatic update checks, and it
does not announce itself on the network (no Bonjour/mDNS, no broadcast discovery, no STUN). There
is no Glide account.

## What Glide sends, and to whom

### Between your own computers (always)

| What | Sent to | When | How to stop it |
|---|---|---|---|
| Screen video, system audio (Mac host), cursor, clipboard (if on), files you transfer | the viewer you paired | while a session runs | end the session, or quit Glide |
| Keyboard and mouse input, clipboard (if on), files you transfer, the viewer's screen size | the host you connect to | while a session runs | disconnect |
| The pairing handshake (public keys, a 6-digit code you compare on both screens) | the other computer | when you pair | don't pair |
| A plain TCP connection attempt, no data | the address you typed | when you press **Test** | don't press Test |

Every session is encrypted end to end (Noise XX with ChaCha20-Poly1305) between the two computers,
and each side only accepts the other's pinned key. The computers involved are always ones you name:
an address you type, a saved connection, or a peer you pick from your Tailscale tailnet. A host
listens for connections (Mac TCP 7420, Windows host TCP 7421; the Windows viewer listens on 7420 only
when you let the Mac connect to the PC), and only paired viewers, or a new viewer during a pairing
window you open, can start a session. See [THREAT_MODEL.md](THREAT_MODEL.md).

### Tailscale (only if you have it)

If Tailscale is installed, Glide runs the local `tailscale status --json` command to show your
tailnet's devices and addresses. That reads information already on your computer; Glide sends
nothing to Tailscale. Glide does not install or configure Tailscale. See [TAILSCALE.md](TAILSCALE.md).

### Installing and updating

The install scripts (`install.sh`, `install.ps1`) and the Homebrew cask download the release from
GitHub when you run them. GitHub sees your IP address and the request, as with any download;
[GitHub's privacy statement](https://docs.github.com/site-policy/privacy-policies/github-general-privacy-statement)
applies, and Homebrew has [its own analytics policy](https://docs.brew.sh/Analytics). Glide itself
never checks for or downloads updates. To avoid the download, install from a file you already have
(`install.sh --app PATH`, `install.ps1 -Zip PATH`) or build from source.

### Managed mode (Glide Cloud)

Managed mode exists for organizations. It is **off** unless an administrator turns it on, by
setting both a `CloudURL` and an `EnrollmentToken` in a macOS configuration profile, Windows Group
Policy, or the MSI's properties ([ENTERPRISE.md](ENTERPRISE.md), [DEPLOYMENT.md](DEPLOYMENT.md)).
There is no built-in address, and a user cannot turn it on: on a Mac, Glide only reads those values
from a configuration profile, and on Windows only from the `Policies\Glide` registry keys.

When it is on, Glide sends to the organization's Glide Cloud address, over HTTPS:

- at enrollment: the device's name (the computer name unless the administrator sets one), whether
  it is a host or a viewer, its platform, OS and Glide versions, tags the administrator chose, and
  the device's public key;
- every 6 hours, and while it stays connected to the service: the OS and Glide versions, and that
  the device is online; the service records the time and the IP address it saw;
- when someone signs in to a viewer: the sign-in goes through the organization's identity provider,
  and the service learns the user's email, name and groups from it;
- during a session: the session itself, relayed as end-to-end encrypted data that the service
  cannot read, and audit events: who ended the session, errors, the number and size of clipboard
  transfers (never their contents), and the number, size and **names** of transferred files (the
  organization can turn file names off with its `audit_file_names` setting). The service stores
  each audit event with the IP address and country it came from.

The service is operated by the Glide maintainers. What it stores, and for how long, is in
[ENTERPRISE.md §10](ENTERPRISE.md#10-data-the-service-keeps); audit events are kept for the
organization's `audit_retention_days`, 365 days unless it chooses otherwise. Glide Cloud is not
generally available yet. To turn managed mode off, the administrator removes the `CloudURL` setting
(or the configuration profile or policy), and revokes the device in the console.

## What stays on your computer

Settings, pairings and keys (`~/Library/Application Support/Glide` on the Mac, `%APPDATA%\Glide`
on Windows) and logs (`~/Library/Logs/glide-host.log`, `%LOCALAPPDATA%\Glide\viewer.log` and
`host.log`). Logs hold connection events, peer names and addresses; Glide never uploads them.
[INSTALL.md](INSTALL.md#6-uninstall) says how to delete all of it.

## System changes

Glide changes your system's configuration only as part of something you choose, and says so first:

| Change | When | Warning |
|---|---|---|
| Starts at login (Mac LaunchAgent or login item; Windows sign-in entry or Startup shortcut) | you choose it in the setup window or run an install script | the setup window's checkbox; macOS shows its background-item notice; `install.ps1` asks |
| Screen Recording and Accessibility permissions (Mac) | the setup window asks | macOS's own permission prompts |
| Windows Firewall rules allowing Glide's own program on its TCP port (Private and Domain networks) | you choose **Allow in Windows Firewall** / **Repair firewall…**, or `install.ps1` asks | the button names the change (Glide Host's repair also asks to confirm, and `install.ps1` asks first), then the Windows administrator (UAC) prompt |
| A virtual display and display mode changes (Mac host) | during a session | on by default and undone when the session ends; see [VIRTUAL_DISPLAY.md](VIRTUAL_DISPLAY.md) |
| Keeps the Mac awake while the host runs, and its display on during a session | while the host runs | listed in `pmset -g assertions` |

The MSI, which administrators use to deploy Glide with Intune, ConfigMgr or Group Policy, has no
dialogs. By default it adds the firewall rules above for its two programs; `DISABLELANMODE=1`
leaves them out. Starting at sign-in and managed mode are off unless the administrator sets their
properties ([DEPLOYMENT.md](DEPLOYMENT.md)). The Mac `.pkg` for MDM installs the host's LaunchAgent
for all users.

## Changes to this policy

Changes to this page are listed in [CHANGELOG.md](../CHANGELOG.md) and its history is in git.
