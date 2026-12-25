<p align="center">
  <picture>
    <source media="(max-width: 640px) and (prefers-color-scheme: dark)" srcset="brand/readme/hero-dark-small.svg">
    <source media="(max-width: 640px)" srcset="brand/readme/hero-light-small.svg">
    <source media="(prefers-color-scheme: dark)" srcset="brand/readme/hero-dark.svg">
    <img src="brand/readme/hero-light.svg" width="100%" alt="Glide. Control your Mac from Windows. Text stays sharp.">
  </picture>
</p>

Glide is a free, open source remote desktop. Sit at your Windows PC and use your Mac: its screen,
sound, clipboard and files, over a direct, encrypted connection between your own two computers.
There is no account to create and nothing to subscribe to.

<p>
  <a href="https://getglide.dev/download/windows"><img src="brand/readme/download-windows.svg" height="60" alt="Download for Windows 10 or 11, 64-bit"></a>
  <a href="https://getglide.dev/download/mac"><img src="brand/readme/download-mac.svg" height="60" alt="Download for Mac: macOS 14 or later, Apple silicon"></a>
</p>

[![Latest release](https://img.shields.io/github/v/release/sudoBrandino/glide?label=release&color=2450E0&labelColor=161D2B)](https://github.com/sudoBrandino/glide/releases/latest)
[![CI](https://img.shields.io/github/actions/workflow/status/sudoBrandino/glide/ci.yml?branch=main&label=CI&labelColor=161D2B)](https://github.com/sudoBrandino/glide/actions/workflows/ci.yml)
[![MIT license](https://img.shields.io/badge/license-MIT-2450E0?labelColor=161D2B)](LICENSE)

[Website](https://getglide.dev) &nbsp;·&nbsp; [Quick start](#quick-start) &nbsp;·&nbsp; [What works today](#what-works-today) &nbsp;·&nbsp; [Compare](#how-it-compares) &nbsp;·&nbsp; [Questions](#questions) &nbsp;·&nbsp; [Docs](#documentation) &nbsp;·&nbsp; [Discussions](https://github.com/sudoBrandino/glide/discussions)

<p align="center">
  <a href="https://getglide.dev">
    <picture>
      <source media="(prefers-reduced-motion: reduce)" srcset="brand/readme/demo-clip-still.webp">
      <img src="brand/readme/demo-clip.webp" width="100%" alt="A Mac inside a Glide window on a Windows PC. A tide chart is dragged aside, the pointer follows its curve, and a comment is typed in the code editor.">
    </picture>
  </a>
  <br>
  <sub>A real Glide session, recorded on a Windows PC: a Mac with two sample windows. The window frame around it is drawn.</sub>
</p>

## Text you can read all day

Video is built for movies, so it throws away three quarters of the color detail. On a film you never
notice. On code, a spreadsheet or a web page, colored letters smear.

Glide does both. While the screen moves, it sends fast video. As soon as it settles, it sends the
picture again with the full color of every pixel.

<picture>
  <source media="(max-width: 640px) and (prefers-color-scheme: dark)" srcset="brand/readme/sharpness-dark-small.svg">
  <source media="(max-width: 640px)" srcset="brand/readme/sharpness-light-small.svg">
  <source media="(prefers-color-scheme: dark)" srcset="brand/readme/sharpness-dark.svg">
  <img src="brand/readme/sharpness-light.svg" width="100%" alt="The same four lines of code twice, enlarged. On the left, while the screen moves, colored letters are slightly smeared. On the right, a moment after it stops, they are crisp.">
</picture>

<sub>An illustration, not a screen recording: real text pixels, enlarged three times, with the same color reduction (4:2:0) applied on the left. <a href="brand/scripts/readme.mjs">How it's made</a>.</sub>

## How it works

<picture>
  <source media="(max-width: 640px) and (prefers-color-scheme: dark)" srcset="brand/readme/lanes-dark-small.svg">
  <source media="(max-width: 640px)" srcset="brand/readme/lanes-light-small.svg">
  <source media="(prefers-color-scheme: dark)" srcset="brand/readme/lanes-dark.svg">
  <img src="brand/readme/lanes-light.svg" width="100%" alt="Your Mac sends its screen and sound to your PC. Your PC sends keyboard and mouse back. Clipboard and files go both ways, directly over your network or Tailscale, encrypted end to end.">
</picture>

- **It feels like the PC you're sitting at.** Ctrl works as Cmd, so Ctrl+C copies. The Mac's pointer
  is drawn as your Windows pointer, touchpads scroll smoothly, and F11 goes full screen.
- **Things move between them.** Copy text or images on one and paste on the other. Drag files onto
  the window to send them to the Mac; copy files in Finder and paste them in Windows Explorer. The
  Mac's sound plays on your PC.
- **Every display.** Switch between the Mac's monitors, or see them all at once, each in its own window. A Mac with no monitor,
  or a laptop with its lid closed, gets a virtual one that matches yours.
- **Private by design.** You pair the two computers once by comparing a six-digit code. After that
  each only accepts the other's key. Glide has [no telemetry](docs/PRIVACY.md) and no account, and it
  looks for new versions only if you say so.

Under the hood both apps are native: Swift, ScreenCaptureKit and VideoToolbox on the Mac; Rust,
Media Foundation and Direct3D 11 on Windows. [Architecture](docs/ARCHITECTURE.md) explains the
pipeline, and [Protocol](docs/PROTOCOL.md) specifies every byte.

## Quick start

You need Glide on both computers. It takes a few minutes.

> [!IMPORTANT]
> Glide isn't signed by Apple or Microsoft yet, so both systems warn you the first time.
> **Mac:** open System Settings → Privacy & Security and click **Open Anyway**.
> **Windows:** SmartScreen shows an unknown publisher; click **More info**, then **Run anyway**.
> To check a file first, compare it with `SHA256SUMS` in the release, or run
> `gh attestation verify <file> --repo sudoBrandino/glide`.

1. **On the Mac,** download the `.dmg` from the
   [latest release](https://github.com/sudoBrandino/glide/releases/latest), drag Glide to
   Applications and open it. In **Settings → This Computer**, turn on **Allow this computer to be
   controlled** and grant the two permissions it asks for: Screen Recording and Accessibility.
2. **On the PC,** download the Windows `.zip`, extract it to a folder you'll keep and run
   `Glide.exe`. Add your Mac by its address, or pick it from your Tailscale devices.
3. **Pair them.** On the Mac click **Pair New Viewer…**, and on the PC click **Pair**. If both
   screens show the same six digits, confirm on both.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="brand/readme/app-windows-dark.webp">
  <img src="brand/readme/app-windows-light.webp" width="100%" alt="Glide on Windows, with a list of computers: three saved Macs, two office computers and one found on Tailscale. Each has a button, Connect or Pair, and a dot shows which are online.">
</picture>
<sub>Glide on Windows, with sample computers.</sub>

<details>
<summary><b>Install from a terminal instead</b></summary>
<br>

```sh
# Mac
curl -fsSL https://raw.githubusercontent.com/sudoBrandino/glide/main/install.sh | bash

# Mac, with Homebrew
brew install --cask sudobrandino/glide/glide-host && glide-setup
```

```powershell
# Windows, in PowerShell
irm https://raw.githubusercontent.com/sudoBrandino/glide/main/install.ps1 | iex
```

The scripts check the download against the release's checksums. Read
[`install.sh`](install.sh) or [`install.ps1`](install.ps1) before you run it.

</details>

The [install guide](docs/INSTALL.md) covers firewalls, updating, uninstalling and troubleshooting.

## What works today

Glide is young. Its author uses it every day on one pair of computers, an Apple silicon Mac and a
PC with an NVIDIA GPU. It works well there and has had little testing elsewhere.

| | Status | Needs |
|---|---|---|
| **Control a Mac from Windows** | Works | Mac: macOS 14 or later, Apple silicon or (from 0.9.9) Intel<br>PC: Windows 10 or 11 (x64). A GPU that decodes HEVC and Microsoft's HEVC Video Extensions make the picture sharper; up to version 0.9.8 Glide needs both |
| **Full-color sharp text** | Works | A Mac with Apple silicon, a recent NVIDIA or Intel GPU in the PC, and Microsoft's HEVC Video Extensions. Otherwise Glide sends the fast video only |
| **Mac without a monitor** | Works, new | Passes its self-test on real hardware; still being checked in everyday sessions |
| **Control a PC from a Mac** | Preview | Picture, sound, keyboard, mouse, clipboard and files. Full-color sharp text after version 0.9.8, if the PC has an NVIDIA graphics card. Tested on one Mac and one PC. [Details](docs/WINDOWS_HOST.md) |
| **Control a Linux PC** | Early preview | [Omarchy](https://omarchy.org), or GNOME and KDE Plasma. From 1.0 on, the release has packages for Arch, Ubuntu, Debian and Fedora. So far tried only in virtual machines. [Details](docs/LINUX_HOST.md) |
| **Away from home** | With [Tailscale](docs/TAILSCALE.md), or new: [your own small server](meet/README.md) | Glide finds your Tailscale devices by itself. The server only introduces your computers, and carries encrypted data where they can't connect directly. There is no public one. Not yet tried between real home networks |

Intel Macs are new in 0.9.9. No real one with a graphics encoder has been tried yet, only GitHub's virtual ones.
[What they can do](docs/INSTALL.md#before-you-start).

Not supported: Linux as the computer you sit at, phones and tablets, and more than one viewer at a time.

The [roadmap](docs/ROADMAP.md) lists every feature and what's next, and the
[changelog](CHANGELOG.md) says what changed in each release.

## How it compares

Glide does one job. If you need more than that, one of these may suit you better.

| | Glide | Jump Desktop | Parsec | RustDesk |
|---|---|---|---|---|
| Open source | Yes, MIT | No[^jump-terms] | No[^parsec-price] | Yes, AGPL-3.0[^rd] |
| Price | Free | Free on Windows; the Mac app is a one-time purchase[^jump-price] | Free for personal use; paid plans add features[^parsec-price] | Free; paid self-hosted plans[^rd-price] |
| Account | None | Required[^jump-start] | Required[^parsec-account] | Needed to connect through its public server[^rd-login] |
| Full color (4:4:4) from a Mac | Yes, once the picture settles | Yes[^jump-codec] | No, Windows hosts only[^parsec-444] | Has a 4:4:4 setting, off by default[^rd-444] |
| Over the internet without a VPN | With your own server | Yes[^jump-net] | Yes[^parsec-net] | Yes[^rd-net] |
| Phones and tablets | No | Yes[^jump-price] | Android[^parsec-444] | Yes[^rd-net] |

<sub>From each project's own pages, read on 22 December 2026. Something out of date? <a href="https://github.com/sudoBrandino/glide/issues/new/choose">Tell us</a>.</sub>

[^jump-terms]: [Jump Desktop terms](https://jumpdesktop.com/terms.html): a proprietary license for the executable.
[^jump-price]: [Jump Desktop pricing](https://jumpdesktop.com/pricing-plans.html).
[^jump-start]: [Jump Desktop quick start](https://docs.jumpdesktop.com/start/quick-start/).
[^jump-codec]: [Jump Desktop codecs](https://docs.jumpdesktop.com/viewer/performance/codecs/).
[^jump-net]: [Jump Desktop connectivity](https://docs.jumpdesktop.com/deployment/connectivity-options/).
[^parsec-price]: [Parsec pricing](https://parsec.app/pricing); the software is licensed under Unity's terms of service.
[^parsec-account]: [Parsec sign-up](https://support.parsec.app/hc/en-us/articles/32361325090836-Sign-Up).
[^parsec-444]: [Parsec compatibility](https://support.parsec.app/hc/en-us/articles/32381568346644-Hardware-and-Software-Compatibility).
[^parsec-net]: [Parsec connectivity](https://support.parsec.app/hc/en-us/articles/32381460716180-Parsec-Connectivity-Requirements).
[^rd]: [RustDesk repository](https://github.com/rustdesk/rustdesk).
[^rd-price]: [RustDesk pricing](https://rustdesk.com/pricing/).
[^rd-login]: [RustDesk wiki: login on the public server](https://github.com/rustdesk/rustdesk/wiki/Login-required-for-public-server).
[^rd-444]: [RustDesk client settings](https://rustdesk.com/docs/en/self-host/client-configuration/advanced-settings/). Its docs don't say whether this covers a Mac host.
[^rd-net]: [RustDesk self-hosting](https://rustdesk.com/docs/en/self-host/) and [client docs](https://rustdesk.com/docs/en/client/).

## Questions

<details>
<summary><b>Is it safe to leave my Mac open to remote control?</b></summary>
<br>

Control is off until you turn it on. Then only computers you've paired can connect: pairing needs
someone at both screens to confirm the same six digits, and each side remembers the other's key.
There is no password to guess. Everything is encrypted between the two computers. Keep Glide on a
network you trust, on Tailscale or behind your own [meeting point](meet/README.md), and don't forward its port to the internet. The
[threat model](docs/THREAT_MODEL.md) says what Glide protects against and what it doesn't.

</details>

<details>
<summary><b>Why does Windows or macOS warn me about it?</b></summary>
<br>

The releases aren't code-signed by a certificate those systems know. The Mac app carries the
project's own certificate and isn't notarized by Apple; the Windows files are unsigned. Each release
says so at the top of its notes. Every file is built from this repository by GitHub Actions and has a
build attestation you can check. See the [code signing policy](docs/CODE_SIGNING.md).

</details>

<details>
<summary><b>The picture looks soft. Why?</b></summary>
<br>

Usually the Mac's resolution doesn't match your monitor's, so the picture is scaled. Pick **Crisp** or
**Retina** under the Mac's display mode in the Glide menu. If text is sharp in black and white but
smeared in color, your PC doesn't decode full-color HEVC: its GPU can't, or Microsoft's HEVC Video
Extensions are missing (**Settings → Picture and sound** says so).
[Troubleshooting](docs/USER_GUIDE.md#troubleshooting) has the steps for 1440p and 4K monitors.

</details>

<details>
<summary><b>How fast is it?</b></summary>
<br>

On an M3 Pro, encoding a frame takes about 10.5 ms at 2560×1440 and about 22 ms at 4K. Those are
measurements of one stage on one Mac, not end-to-end delay: the full screen-to-screen test on a real
network hasn't been run yet. Glide's stats overlay shows the timing of each stage on your own
hardware. [Latency](docs/LATENCY.md) has the method and all the numbers.

</details>

<details>
<summary><b>Do I need Tailscale?</b></summary>
<br>

No. On the same network, add the Mac by its address. Tailscale is the easy way to reach it from
somewhere else, and Glide lists your Tailscale devices if it's installed.

</details>

<details>
<summary><b>Which ports does it use?</b></summary>
<br>

The Mac listens on port 7420, TCP and UDP. Video uses UDP and falls back to TCP if UDP is blocked. If
only the Mac can reach the PC, the Mac can
[open the connection instead](docs/USER_GUIDE.md#network-model). A PC you control from a Mac listens
on port 7421: TCP only in 0.9.7, and video over UDP too from 0.9.8 on.

</details>

## Documentation

| Using Glide | How it's built |
|---|---|
| [Install guide](docs/INSTALL.md) | [Architecture](docs/ARCHITECTURE.md) |
| [User guide](docs/USER_GUIDE.md): features, settings, troubleshooting | [Protocol](docs/PROTOCOL.md) and [threat model](docs/THREAT_MODEL.md) |
| [Tailscale](docs/TAILSCALE.md) | [Latency](docs/LATENCY.md): measurements and method |
| [Displays](docs/DISPLAY_MANAGEMENT.md) and the [virtual display](docs/VIRTUAL_DISPLAY.md) | [Building from source](docs/BUILDING.md) |
| Control [a PC from a Mac](docs/WINDOWS_HOST.md) or [a Linux PC](docs/LINUX_HOST.md) (previews) | [Windows app reference](windows/README.md) |
| [Security keys](docs/SECURITY_KEYS.md) (experimental) | [Roadmap](docs/ROADMAP.md) |
| [For organizations](docs/DEPLOYMENT.md): MDM, Intune, Group Policy | [Brand guide](brand/BRAND_GUIDE.md) |

## Contributing

Bug reports, fixes and ideas are welcome, and so are reports that it just works on hardware the
author doesn't have. Start with [CONTRIBUTING.md](CONTRIBUTING.md); everyone taking part follows the
[code of conduct](CODE_OF_CONDUCT.md).

- **Something's broken?** [Open an issue](https://github.com/sudoBrandino/glide/issues/new/choose).
- **A question or an idea?** [Start a discussion](https://github.com/sudoBrandino/glide/discussions).
- **A security problem?** Report it [privately](SECURITY.md), not in an issue.
- **News?** Follow [@getglidedev on X](https://x.com/getglidedev).

## Signing and privacy

The Windows files are unsigned today, and the Mac app isn't notarized by Apple. Every download is
built from this repository by GitHub Actions, listed in the release's `SHA256SUMS` and covered by a
build attestation you can check. [`docs/CODE_SIGNING.md`](docs/CODE_SIGNING.md) says how releases are
built, who approves them and how to verify a file.

**Privacy:** this program will not transfer any information to other networked systems unless
specifically requested by the user or the person installing or operating it. In normal use Glide
talks only to the computers you pair; an organization's administrator can turn on managed mode,
which also talks to Glide Cloud. Details: [`docs/PRIVACY.md`](docs/PRIVACY.md).

## License

[MIT](LICENSE). The bundled brand fonts are under the SIL Open Font License. What else Glide contains, and
its licenses: [`THIRD_PARTY_NOTICES.txt`](THIRD_PARTY_NOTICES.txt).
