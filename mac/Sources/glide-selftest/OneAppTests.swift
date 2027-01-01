import Foundation
import GlideCore

/// Glide.app (docs/design/ONE_APP.md): the switch at launch and on upgrade, how the app starts,
/// Dock icon / menu bar / quit, the session list, and the Glide Host.app → Glide.app upgrade.
func oneAppTests() {
    print("one app:")
    // "Allow this computer to be controlled" at launch.
    func initial(saved: Bool? = nil, unreadable: Bool = false, existed: Bool = false, login: Bool = false, system: Bool = false) -> AllowControl.State {
        AllowControl.initial(saved: saved, unreadable: unreadable, hostConfigExisted: existed, loginItemRegistered: login, systemAgent: system)
    }
    check(initial() == .init(on: false, locked: false, source: .newInstall, save: true), "new install: off, and saved as off")
    check(initial(existed: true) == .init(on: true, locked: false, source: .upgradeHostConfig, save: true), "upgrade with host.json: on, saved")
    check(initial(login: true) == .init(on: true, locked: false, source: .upgradeLoginItem, save: true), "upgrade with a login item / LaunchAgent only: on, saved")
    check(initial(existed: true, login: true).on, "upgrade with both: on")
    check(initial(saved: false, existed: true, login: true) == .init(on: false, locked: false, source: .saved, save: false),
          "turned off before: stays off even with host.json and a login item")
    check(initial(saved: true) == .init(on: true, locked: false, source: .saved, save: false), "saved on: on, nothing written")
    check(initial(saved: false, system: true) == .init(on: true, locked: true, source: .systemAgent, save: true),
          "organization's system agent: on and locked, whatever was saved")
    check(initial(saved: true, system: true).save == false, "system agent with on saved: nothing written")
    let damaged = initial(unreadable: true, existed: true, login: true)
    check(damaged == .init(on: false, locked: false, source: .unreadable, save: false), "damaged host.json with a login item: off, nothing written")
    check(initial(unreadable: true, existed: true, system: true).on, "damaged host.json with the organization's system agent: still on")
    // A new install saves off, so host.json created later (Settings) never reads as an upgrade.
    let next = initial(saved: initial().on, existed: true)
    check(!next.on && next.source == .saved, "second launch after a new install stays off")
    check(AllowControl.describe(initial()).contains("off"), "described: \(AllowControl.describe(initial()))")

    // How the app starts.
    check(AppLaunch.mode(launchd: true, allowControl: true) == .background, "launchd + on: background, menu bar only")
    check(AppLaunch.mode(launchd: true, allowControl: false) == .removeLoginItem, "launchd + off: remove the login item and exit")
    check(AppLaunch.mode(launchd: true, allowControl: damaged.on, unreadable: true) == .window, "launchd + damaged host.json: window, and the login item stays")
    check(AppLaunch.mode(launchd: true, allowControl: true, unreadable: true) == .background, "launchd + system agent + damaged host.json: background")
    check(AppLaunch.mode(launchd: false, allowControl: true) == .window, "opened by hand + on: window")
    check(AppLaunch.mode(launchd: false, allowControl: false) == .window, "opened by hand + off: window")

    // Dock icon, menu bar, or not running.
    check(AppPresence.decide(hostingOn: false, openWindows: 1) == .regular, "a window open, hosting off: Dock icon")
    check(AppPresence.decide(hostingOn: true, openWindows: 2) == .regular, "windows open, hosting on: Dock icon")
    check(AppPresence.decide(hostingOn: true, openWindows: 0) == .accessory, "no window, hosting on: menu bar only")
    check(AppPresence.decide(hostingOn: false, openWindows: 0) == .quit, "no window, hosting off: quit")
    check(AppPresence.decide(hostingOn: false, openWindows: 0, busy: true) == .accessory, "no window, hosting off, installing: stay")
    check(AppPresence.showsStatusItem(hostingOn: true) && !AppPresence.showsStatusItem(hostingOn: false), "menu-bar icon only while hosting")

    // Sessions: several at once, one per computer.
    final class S {}
    var list = SessionList<S>()
    let a = S(), b = S(), c = S()
    let ka = SessionList<S>.key(connectionID: "abc", pinKey: "10.0.0.5:7421")
    let kb = SessionList<S>.key(connectionID: nil, pinKey: "10.0.0.6:7421")
    check(ka == "connection:abc" && kb == "target:10.0.0.6:7421" && SessionList<S>.cloudKey(hostID: "h1") == "cloud:h1", "session keys")
    check(list.add(a, key: ka) && list.add(b, key: kb) && list.count == 2, "two computers: two sessions")
    check(!list.add(c, key: ka) && list.count == 2 && list.session(for: ka) === a, "the same computer again: its session, not a second one")
    check(!list.add(a, key: "connection:other"), "a session is listed once")
    check(list.active(isKey: { $0 === b }, isMain: { $0 === a }) === b, "menu commands act on the key window's session")
    check(list.active(isKey: { _ in false }, isMain: { $0 === a }) === a, "else the main window's")
    check(list.active(isKey: { _ in false }, isMain: { _ in false }) === b, "else the newest")
    check(list.remove(a) && !list.remove(a) && list.count == 1 && !list.contains(a), "a session that ends is removed once")
    check(list.add(c, key: ka), "the computer can be opened again after its session ended")
    _ = list.remove(b); _ = list.remove(c)
    check(list.isEmpty && list.active(isKey: { _ in true }, isMain: { _ in true }) == nil, "empty list")

    // Command names and bundle paths.
    let id1 = "dev.brandino.glide.host"
    check(GlideAppBundle.command(argv0: "/Applications/Glide.app/Contents/MacOS/Glide") == .host, "Glide: host command line")
    check(GlideAppBundle.command(argv0: "/opt/homebrew/bin/glide-viewer") == .viewer, "glide-viewer: viewer command line")
    check(GlideAppBundle.command(argv0: "glide-host") == .host, "glide-host: host command line")
    let app = "/Applications/Glide.app", old = "/Applications/Glide Host.app"
    check(GlideAppBundle.startsApp(program: app + "/Contents/MacOS/Glide", app: app), "the executable starts the app")
    check(GlideAppBundle.startsApp(program: app + "/Contents/MacOS/glide-host", app: app), "the glide-host link starts the app")
    check(!GlideAppBundle.startsApp(program: app + "/Contents/MacOS/glide-viewer", app: app), "the viewer link isn't a LaunchAgent program")
    check(!GlideAppBundle.startsApp(program: old + "/Contents/MacOS/glide-host", app: app), "Glide Host.app doesn't start Glide.app")
    check(GlideAppBundle.upgradedPath(existing: old) == app, "upgrade: Glide Host.app → Glide.app in the same folder")
    check(GlideAppBundle.upgradedPath(existing: "/Users/you/Applications/Glide.app") == "/Users/you/Applications/Glide.app", "upgrade in place")
    check(GlideAppBundle.appPath(ofProgram: old + "/Contents/MacOS/glide-host") == old, "program → app")
    check(GlideAppBundle.appPath(ofProgram: "/usr/local/bin/glide-host") == nil, "a bare binary has no app")

    // Homebrew's links (/opt/homebrew/bin/glide-viewer → …/Glide.app/Contents/MacOS/glide-viewer):
    // run as the same command inside the app, so Bundle.main is Glide.app.
    let brew = "/opt/homebrew/bin/glide-viewer", real = app + "/Contents/MacOS/Glide"
    check(GlideAppBundle.inAppCommand(resolvedExecutable: real, invokedAs: brew, currentExecutable: brew) == app + "/Contents/MacOS/glide-viewer",
          "a link outside the app: the viewer command inside it")
    check(GlideAppBundle.inAppCommand(resolvedExecutable: real, invokedAs: "glide-host", currentExecutable: "/opt/homebrew/bin/glide-host") == app + "/Contents/MacOS/glide-host",
          "the glide-host link too")
    check(GlideAppBundle.inAppCommand(resolvedExecutable: real, invokedAs: "glide", currentExecutable: "/usr/local/bin/glide") == app + "/Contents/MacOS/Glide",
          "another link name: the app's executable")
    check(GlideAppBundle.inAppCommand(resolvedExecutable: real, invokedAs: app + "/Contents/MacOS/glide-viewer", currentExecutable: app + "/Contents/MacOS/glide-viewer") == nil,
          "already inside the app: nothing to do (no exec loop)")
    check(GlideAppBundle.inAppCommand(resolvedExecutable: "/Users/you/glide/mac/.build/release/glide-host", invokedAs: "glide-viewer", currentExecutable: "/tmp/glide-viewer") == nil,
          "a bare swift build binary: no app to run")

    // Only Glide is replaced or deleted at a Glide path ("Glide.app" is a common name).
    check(GlideAppBundle.mayReplace(existingBundleID: id1, bundleID: id1), "Glide.app with this bundle id: replaced")
    check(GlideAppBundle.mayReplace(existingBundleID: "io.github.sudobrandino.glide.host", bundleID: id1), "an earlier bundle id: replaced")
    check(!GlideAppBundle.mayReplace(existingBundleID: "com.example.glide", bundleID: id1), "another app called Glide.app: refused")
    check(!GlideAppBundle.mayReplace(existingBundleID: nil, bundleID: id1) && !GlideAppBundle.mayReplace(existingBundleID: "", bundleID: id1),
          "no readable bundle id: refused")

    // glide-viewer from a terminal never hosts.
    check(ViewerLaunch.decide(running: true, inApp: true) == .handToRunning && ViewerLaunch.decide(running: true, inApp: false) == .handToRunning,
          "glide-viewer with Glide running: hand it the connection")
    check(ViewerLaunch.decide(running: false, inApp: true) == .openApp, "glide-viewer, Glide not running: open Glide.app (Launch Services)")
    check(ViewerLaunch.decide(running: false, inApp: false) == .viewerOnly, "glide-viewer outside an app: viewer only in this process")
    check(ViewerLaunch.refusal(reply: "ok") == nil, "the running Glide took it")
    check(ViewerLaunch.refusal(reply: "error unknown command") == .runHere && ViewerLaunch.refusal(reply: nil) == .runHere,
          "a Glide Host before 0.8 (no viewer), or gone: run the session here, viewer only")
    check(ViewerLaunch.refusal(reply: "error bad options") == .fail("error bad options"), "another refusal: fail")

    // install.sh's LaunchAgent that started Glide Host.app now starts Glide.app.
    let id = "dev.brandino.glide.host"
    check(HostInstance.retargetsAgent(label: id, program: old + "/Contents/MacOS/glide-host", bundleID: id, oldApp: old, installedApp: app),
          "upgrade: Glide Host.app's LaunchAgent is moved to Glide.app")
    check(!HostInstance.retargetsAgent(label: "com.example.glide.host", program: old + "/Contents/MacOS/glide-host", bundleID: id, oldApp: old, installedApp: app),
          "another label is not moved")
    check(!HostInstance.retargetsAgent(label: id, program: "/Users/you/Downloads/Glide Host.app/Contents/MacOS/glide-host", bundleID: id, oldApp: old, installedApp: app),
          "a LaunchAgent for another copy is not moved")
    check(!HostInstance.retargetsAgent(label: id, program: app + "/Contents/MacOS/Glide", bundleID: id, oldApp: app, installedApp: app), "same app: kept, not moved")
    check(HostInstance.keepsAgent(label: id, program: app + "/Contents/MacOS/Glide", bundleID: id, installedApp: app), "a LaunchAgent starting Glide is kept")
}
