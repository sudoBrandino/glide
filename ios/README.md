# Glide for iPhone and iPad

Controls a Mac, a Windows PC or a Linux computer that runs Glide. How it works and why:
[docs/design/IOS.md](../docs/design/IOS.md).

| Folder | What |
|---|---|
| `Glide/` | the app: SwiftUI for the lists and cards, UIKit for the picture, touches and keyboards |
| `Kit/` | everything without a screen: the session, gestures, zoom, keys, saved computers. Compiles and is tested on Linux too |
| `Kit/Core/GlideCore` | a link to `mac/Sources/GlideCore`: the same files as in the Mac app |
| `UITests/` | goes through the whole app once and takes pictures |

## First connection

1. On the computer you want to control, install Glide, open its page **This computer** (on a Mac: **Settings → This
   Computer**) and turn on **Allow this computer to be controlled**. A Mac asks for two permissions, and Windows or Linux
   may ask about the firewall.
2. On the same page choose **Pair a computer** (on a Mac: **Pair New Viewer…**).
3. In the app, allow it to find devices in your network. The computer shows up; tap **Pair**, or enter its address.
4. The app shows six digits. A Mac shows them, too: compare. Windows and Linux ask for them: type them there.

Both must be in the same network, or connected with a VPN such as Tailscale. Once paired, a computer can also be reached
through a [meeting point](../meet/README.md), a small server of your own: **Settings → From anywhere**. There is no public one.

## Build

Open `Glide.xcodeproj` in Xcode 26 or newer (iOS 17 or newer on the device). A simulator needs no Apple
account; for a device choose your team under Signing & Capabilities, without committing it.

The logic alone, on a Mac or on Linux: `cd ios/Kit && swift test`.

On a Mac that deletes `ios/Kit/Package.resolved`, because the package needs other packages only on Linux. Don't commit
that: `git checkout ios/Kit/Package.resolved` brings it back. CI fails without the file.

## TestFlight

Xcode Cloud builds, signs and numbers what goes to TestFlight; no key or password is in this repository or with its
maintainers. Such a build is started by hand and never by a pull request. Build only from the public `main`: the
source of every build that somebody gets has to be public.

The version is the one in `VERSION`, without a suffix such as `-rc.1`, which Apple refuses. The build number is Xcode Cloud's. **Settings** in the app shows both.

## Test

`.github/workflows/ios.yml` builds the app and runs `UITests` on an iPhone and an iPad simulator against
`tools/mock_host.py`. On a pull request it only tests the logic; the simulators run for the branch `wip/ios`, or by hand.
