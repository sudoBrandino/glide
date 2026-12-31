<p align="center">
  <picture>
    <source media="(max-width: 640px) and (prefers-color-scheme: dark)" srcset="brand/readme/hero-dark-small.svg">
    <source media="(max-width: 640px)" srcset="brand/readme/hero-light-small.svg">
    <source media="(prefers-color-scheme: dark)" srcset="brand/readme/hero-dark.svg">
    <img src="brand/readme/hero-light.svg" width="100%" alt="Glide. Sit at one computer. Use any other. Text stays sharp.">
  </picture>
</p>

Glide is one remote desktop for all your computers. Sit at any of them and use any other, Mac,
Windows or Linux: its screen, sound, clipboard and files, over a direct, encrypted connection between
the two. It is free and open source, with no account to create and nothing to subscribe to.

<p>
  <a href="https://getglide.dev/download/windows"><img src="brand/readme/download-windows.svg" height="60" alt="Download for Windows 10 or 11, 64-bit"></a>
  <a href="https://getglide.dev/download/mac"><img src="brand/readme/download-mac.svg" height="60" alt="Download for Mac: macOS 15 or later"></a>
  <a href="https://apps.microsoft.com/detail/9P877TKWC1LW"><picture><source media="(prefers-color-scheme: dark)" srcset="https://get.microsoft.com/images/en-us%20light.svg"><img src="https://get.microsoft.com/images/en-us%20dark.svg" height="60" alt="Get it from Microsoft"></picture></a>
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
picture again with the full color of every pixel, if [both computers can](#what-works-today).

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
  <img src="brand/readme/lanes-light.svg" width="100%" alt="The computer you use sends its screen and sound to the one where you sit. Keyboard and mouse go back. Clipboard and files go both ways, directly over your network or Tailscale, encrypted end to end.">
</picture>

- **Your hands know it already.** Between a Mac and the others, the shortcuts are translated: Ctrl+C on
  a PC copies on the Mac, and ⌘C on the Mac copies on the PC. The other computer's pointer is drawn as
  your own.
- **Things move between them.** Copy text, pictures or files on one and paste them on the other, or drag
  files onto the window. You hear what plays there. From a Mac, **Show Files** opens the other computer's
  folders in a window.
- **Every display.** Switch between the other computer's monitors, or see them all at once, each in its
  own window. A PC's monitor takes the size that suits yours while you are connected. A Mac without a monitor, or a
  laptop with its lid closed, gets a virtual one that matches yours.
- **As if you were there.** Wake it in your own network, lock it, restart it, or [hide its screen](docs/USER_GUIDE.md#hide-the-screen) while you work.
  Touchscreens, pens and game controllers go along, [as far as the other system takes them](#what-works-today).
- **Private by design.** You pair two computers once with a six-digit code. After that
  each only accepts the other's key. Glide has [no telemetry](docs/PRIVACY.md) and no account, and it
  looks for new versions only if you say so.

Under the hood the apps are native: Swift, ScreenCaptureKit and VideoToolbox on the Mac; Rust with
Media Foundation and Direct3D 11 on Windows, and with PipeWire and Wayland on Linux. [Architecture](docs/ARCHITECTURE.md) explains the
pipeline, and [Protocol](docs/PROTOCOL.md) specifies every byte.

## Quick start

For your first connection, put both computers on the same trusted network and sign in to each
desktop. Keep both screens in reach. Only the computer you want to control needs to allow access.

1. **Open Glide on both computers.**
   - **Mac:** Open the [disk image](https://getglide.dev/download/mac), drag Glide to Applications,
     eject the disk image and open Glide from Applications.
   - **Windows:** Get Glide from the [Microsoft Store](https://apps.microsoft.com/detail/9P877TKWC1LW)
     or [download the ZIP](https://getglide.dev/download/windows). [Verify it](docs/INSTALL.md#1-verify-the-download),
     extract it to a folder you'll keep and run `Glide.exe`.
   - **Linux** (preview): [Install your distribution's package](docs/LINUX_HOST.md#install) and open Glide.
2. **On the computer you want to control**, choose **Set up this computer** (**Set Up This Mac…**
   on a Mac) or open **Settings → This computer**. Turn on **Allow this computer to be controlled**.
   - On a Mac, choose **Allow…** for screen recording, restart Glide when prompted, then
     [allow the mouse and keyboard](docs/INSTALL.md#23-grant-screen-recording-and-accessibility).
   - If Windows asks, allow Glide on private networks. Review and approve the firewall changes
     if Glide offers **Repair** (Windows) or **Allow Glide…** (Linux).
3. **On that same computer**, choose **Pair a computer** (**Pair New Viewer…** on Mac).
   You have two minutes to connect. Choose it again if time runs out.
4. **Where you're sitting**, choose **Add computer**. Select the nearby computer or enter the
   address shown under **This computer** on the other screen. Choose **Add and connect**.
   If it's already in your list, choose **Pair** (**Connect** on Mac).
5. **Check the six digits shown where you're sitting.**
   - Controlling a **Mac**? Confirm on both screens only if the codes match.
   - Controlling **Windows or Linux**? Type the digits on that computer. Once it accepts them,
     confirm where you're sitting. Cancel if it rejects the code.

If Linux asks which screen to share, choose it on that PC. When the other desktop opens in a
window, try moving the pointer and opening a folder. Next time, choose **Connect**. To connect
in the opposite direction, swap roles and repeat steps 2–5.

> [!IMPORTANT]
> The Windows ZIP and MSI are unsigned. [Verify the download](docs/INSTALL.md#1-verify-the-download)
> before running it. If SmartScreen then shows an unknown publisher, choose **More info → Run anyway**.
> If Smart App Control blocks it, use the signed Store app for ordinary sessions.
> [Secure Screens](docs/WINDOWS_HOST.md#secure-screens) requires the all-users MSI on Windows and a Mac viewer.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="brand/readme/app-windows-dark.webp">
  <img src="brand/readme/app-windows-light.webp" width="100%" alt="Glide on Windows, with a list of computers: Macs, Windows PCs and a Linux PC. Each has a button, Connect or Pair, and a dot shows which are online.">
</picture>
<sub>Glide on Windows, with sample computers.</sub>

<details>
<summary><b>Install from a terminal instead</b></summary>
<br>

```sh
# Mac (enables remote control) and Linux (preview)
curl -fsSL https://raw.githubusercontent.com/sudoBrandino/glide/main/install.sh | bash

# Mac, with Homebrew (omit && glide-setup to use this Mac only as a viewer)
brew install --cask sudobrandino/glide/glide-host && glide-setup
```

```powershell
# Windows, in PowerShell
irm https://raw.githubusercontent.com/sudoBrandino/glide/main/install.ps1 | iex
```

The scripts check the download against the release's checksums. Read
[`install.sh`](install.sh) or [`install.ps1`](install.ps1) before you run it.

</details>

See the install guide for [updates](docs/INSTALL.md#5-update) and
[troubleshooting your first connection](docs/INSTALL.md#7-troubleshooting).

## What works today

Glide is young, also at 1.0. Its author uses it every day on an Apple silicon Mac and a PC with an NVIDIA graphics
card. It works well there and has had little testing elsewhere. Much in 1.0 is new, and what hasn't been tried on real
computers yet says so here. Left: where you sit. Top: what you use.

| | A Mac | A Windows PC | A Linux PC |
|---|---|---|---|
| **At a Mac** | New: not yet tried with two real Macs | Works. Newer than the other way round, tried with one Mac and one PC | Preview, tried with Linux in a virtual machine |
| **At a Windows PC** | Works, in daily use | New: not yet tried with two real PCs | Preview, not yet tried |
| **At a Linux PC** | Preview, tried with Linux in a virtual machine | Preview, not yet tried | Preview, not yet tried |

| | Status |
|---|---|
| **Full-color sharp text** | The computer you use must send it: a Mac with Apple silicon, or a PC with an NVIDIA graphics card. Yours must show it: most Macs with Apple silicon, or a PC with a recent NVIDIA or Intel graphics card and Microsoft's HEVC Video Extensions. Otherwise you get the fast video only |
| **A Mac without a monitor** | Works, and is new: it passes its self-test on real hardware and is still being checked in everyday use |
| **A PC without a graphics card** | New, not yet tried on a real one. It can be used, and can show other computers. The processor makes the picture, so a large display is less smooth |
| **Every display at once** | New. Not yet tried with several real monitors, and [not on every Linux desktop](docs/USER_GUIDE.md#every-display-at-once) |
| **Away from home** | With [Tailscale](docs/TAILSCALE.md), or new: [a small server of your own](meet/README.md). It only introduces your computers, and carries encrypted data where they can't connect directly. **Glide doesn't offer a public one.** Not yet tried between real home networks |
| **Microphone** | New, not yet tried on real computers. Programs on a Linux computer can use yours. Macs and Windows PCs can't take one yet |
| **Game controllers, touch and pen** | New, not yet tried with real devices. A Mac takes pens, and touch as a mouse, but no controllers. A Windows PC takes controllers only if the ViGEmBus driver is already there. [All the details](docs/USER_GUIDE.md#game-controllers-touch-and-pen) |
| **Waking, locking, restarting, and hiding the screen** | New, not yet tried on real computers. You can hide the screen on a Mac, on Windows 10 version 2004 or later, and on Linux only with Hyprland or Sway. [What can still show](docs/USER_GUIDE.md#hide-the-screen) |
| **Unlock a Windows PC and answer administrator prompts** | [Secure Screens](docs/WINDOWS_HOST.md#secure-screens) in Glide 1.1.1 lets you grant either permission to a Mac. Requires the all-users MSI and a signed-in Windows session |
| **iPhone and iPad** | An app is in testing. It can't be downloaded yet |

**What you need:** a Mac with macOS 15 or later (Intel Macs are new and [can do a little less](docs/INSTALL.md#before-you-start)),
Windows 10 or 11 (64-bit), or Linux with [Omarchy, GNOME or KDE Plasma](docs/LINUX_HOST.md). On Windows, a graphics
card that decodes HEVC and Microsoft's HEVC Video Extensions make the picture better, but Glide works without.

Not supported: Android, and more than one viewer at a time.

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
| Over the internet without a VPN | Only with a server of your own | Yes[^jump-net] | Yes[^parsec-net] | Yes[^rd-net] |
| Phones and tablets | Not yet: iPhone and iPad are in testing | Yes[^jump-price] | Android[^parsec-444] | Yes[^rd-net] |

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
<summary><b>Is it safe to leave my computer open to remote control?</b></summary>
<br>

Control is off until you turn it on. Then only computers you've paired can connect: pairing needs
someone who sees both screens and confirms the same six digits, and each side remembers the other's key.
There is no password to guess. Everything is encrypted between the two computers. Keep Glide on a
network you trust, on Tailscale or behind your own [meeting point](meet/README.md), and don't forward its port to the internet. The
[threat model](docs/THREAT_MODEL.md) says what Glide protects against and what it doesn't.

</details>

<details>
<summary><b>Why does Windows warn me about it?</b></summary>
<br>

Microsoft signs the Store app. The Windows executables in the ZIP and the MSI are unsigned.
You can [verify either download](docs/INSTALL.md#1-verify-the-download) against the release
checksums and GitHub build attestations. See the [code signing policy](docs/CODE_SIGNING.md).

</details>

<details>
<summary><b>The picture looks soft. Why?</b></summary>
<br>

Usually the other computer's resolution doesn't match your monitor's, so the picture is scaled. On a Mac you
use, pick **Crisp** or **Retina** under its display mode in the Glide menu. If text is sharp in black and white
but smeared in color, one of the two computers can't do [full color](#what-works-today). On a Windows PC,
**Settings → Picture and sound** says whether only Microsoft's HEVC Video Extensions are missing.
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

No. In the same network, computers that wait to be paired show up by themselves. Tailscale is the easy way to reach one
from somewhere else, and Glide lists your Tailscale devices if it's installed. The other way is
[a small server of your own](meet/README.md): Glide doesn't run one for you.

</details>

<details>
<summary><b>Which ports does it use?</b></summary>
<br>

A computer that may be controlled listens on one TCP port: 7420 on a Mac, 7421 on Windows, 7422 on
Linux. You don't have to type it: Glide finds the right one. Video uses UDP and falls back to TCP if UDP is
blocked. If only a Mac can reach your PC, and not the other way round, the Mac can
[open the connection instead](docs/USER_GUIDE.md#network-model).

</details>

## Documentation

| Using Glide | How it's built |
|---|---|
| [Install guide](docs/INSTALL.md) | [Architecture](docs/ARCHITECTURE.md) |
| [User guide](docs/USER_GUIDE.md): features, settings, troubleshooting. Also [sending files](docs/FILE_TRANSFERS.md) and [accessibility](docs/ACCESSIBILITY.md) | [Protocol](docs/PROTOCOL.md) and [threat model](docs/THREAT_MODEL.md) |
| [Tailscale](docs/TAILSCALE.md) | [Latency](docs/LATENCY.md): measurements and method |
| [Displays](docs/DISPLAY_MANAGEMENT.md) and the [virtual display](docs/VIRTUAL_DISPLAY.md) | [Building from source](docs/BUILDING.md) |
| Using [a Windows PC from a Mac](docs/WINDOWS_HOST.md), and [Linux](docs/LINUX_HOST.md) (preview) | [Windows app reference](windows/README.md) |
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

The Mac app is signed with an Apple Developer ID and notarized by Apple. The Windows files are unsigned today (the Microsoft Store signs its own). Every download is
built from this repository by GitHub Actions, listed in the release's `SHA256SUMS` and covered by a
build attestation you can check. [`docs/CODE_SIGNING.md`](docs/CODE_SIGNING.md) says how releases are
built, who approves them and how to verify a file.

**Privacy:** this program will not transfer any information to other networked systems unless
specifically requested by the user or the person installing or operating it. In normal use Glide
talks only to the computers you pair. If you ask for it, it also uses a server of your own and looks for new versions
on GitHub. An organization's administrator can turn on managed mode, which talks to Glide Cloud. Details: [`docs/PRIVACY.md`](docs/PRIVACY.md).

## License

[MIT](LICENSE). The bundled brand fonts are under the SIL Open Font License. What else Glide contains, and
its licenses: [`THIRD_PARTY_NOTICES.txt`](THIRD_PARTY_NOTICES.txt).
