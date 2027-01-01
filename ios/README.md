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
3. Allow Glide to find nearby devices. Check the name and address, then tap **Pair**. If the computer
   doesn’t appear, choose **Search again** or **Type its address** and tap **Connect** after entering it.
   You can omit the port unless you changed it.
4. The app shows six digits. On a Mac, compare them and confirm on both devices only if they match.
   On Windows or Linux, type the digits on the computer. If it accepts them, tap **Yes, accepted** in the app.

If the app asks you to start pairing, leave it open while you do that on the computer. Glide tries again automatically.

Pair on the same network or over a VPN. In **Computers**, tap the **picture** to connect or the
**name** to see details. To update the saved address, edit **Address** and tap **Save**.

Before leaving home, connect once on home Wi-Fi from the iPhone or iPad you'll take with you.
Expand **Other addresses** in the computer's details if shown. Names ending in `.local` may fail
over a VPN. Away from home, turn on a VPN that reaches the computer and tap the same picture.
If the connection drops as you leave Wi-Fi, return to Glide and tap **Try now** between attempts.
See [saving both addresses](../docs/USER_GUIDE.md#find-a-computer-and-reconnect-over-a-vpn) and
[troubleshooting](../docs/USER_GUIDE.md#troubleshooting).

After pairing, you can also use your own [meeting point](../meet/README.md) under **Settings → From anywhere**.
There is no public one.

## In a session

Tap the thin handle at the screen edge, then **More**.

- **Whole picture** shows all four edges. **Fill height** enlarges a wide desktop on a landscape
  iPad. Swipe sideways to see the edges. Both change only your view.
- **[Match iPad](../docs/USER_GUIDE.md#match-a-mac-to-the-ipad-window-11)** remembers a choice for
  one Mac. Choose **Fit whole desktop** to keep its resolution or **Resize this Mac display…** to
  fit your existing desktop to the window on a supported Mac. An extra virtual display is a separate
  desktop. Choose **Use default zoom** to return to the usual iPad zoom controls.

The [iPhone and iPad guide](../docs/USER_GUIDE.md#iphone-and-ipad) covers finding saved computers, limiting
frame rate and pinning shortcuts in 1.1. See also [file transfers and folder search](../docs/USER_GUIDE.md#files-on-iphone-and-ipad).

## Build

Open `Glide.xcodeproj` in Xcode 27.3 (27C47) (iOS 17 or newer on the device). A simulator needs no Apple
account; for a device choose your team under Signing & Capabilities, without committing it.

The logic alone, on a Mac or on Linux: `cd ios/Kit && swift test`.

Most of those tests talk to `tools/mock_host.py`, so `python3` needs the packages in `tools/requirements.txt`. Six of them use
other loopback addresses. Linux has those, a Mac doesn't: add them with `sudo ifconfig lo0 alias ADDRESS` for 127.0.0.2, 127.0.7.22
and 127.0.7.23, and take them away again with `-alias`.

On a Mac that deletes `ios/Kit/Package.resolved`, because the package needs other packages only on Linux. Don't commit
that: `git checkout ios/Kit/Package.resolved` brings it back. CI fails without the file.

## TestFlight

The [answers to Apple's encryption questions](AppStore.md#encryption) are in `Info.plist`.
Read there what makes a new answer necessary. Xcode Cloud blocks archives while the
answer is missing. Local builds and tests can continue.

Select Xcode 27.3 (27C47) for the distribution workflow. Xcode Cloud builds, signs and numbers what goes to TestFlight; no key or password is in this repository or with its
maintainers. Such a build is started by hand and never by a pull request. Build only from the public `main`: the
source of every build that somebody gets has to be public.

The version is the one in `VERSION`, without a suffix such as `-rc.1`, which Apple refuses. The build number is Xcode Cloud's. **Settings** in the app shows both.

## Test

`.github/workflows/ios.yml` builds the app and runs `UITests` on an iPhone and an iPad simulator against
`tools/mock_host.py`. On a pull request it only tests the logic; the simulators run for the branch `wip/ios`, or by hand.

The two simulator jobs queue alongside the Linux logic tests. **App (iPhone)** checks the phone and power and privacy controls.
**App (iPad)** checks the tablet and the smallest phone at the largest text size. Each job verifies the
events received by its own mock hosts and uploads logs and screenshots as `ios-walk-DEVICE-ATTEMPT`.
If a hosted Mac disconnects during a manual run, CI can retry the failed jobs up to twice. A failed test
needs investigation. Rerun only the failed job when the revision is unchanged.

Logic and both simulator jobs must pass before distributing an iOS build. They run separately from desktop packaging.
See [Releasing Glide](../docs/RELEASING.md#desktop-and-ios-checks).
