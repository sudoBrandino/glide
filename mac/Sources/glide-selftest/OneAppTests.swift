import Foundation
import GlideCore

/// Glide.app (docs/design/ONE_APP.md): the switch at launch and on upgrade, how the app starts,
/// Dock icon / menu bar / quit, the session list, and the Glide Host.app → Glide.app upgrade.
func oneAppTests() {
    print("one app:")
    // "Allow this computer to be controlled" at launch.
    func initial(saved: Bool? = nil, existed: Bool = false, login: Bool = false, system: Bool = false) -> AllowControl.State {
        AllowControl.initial(saved: saved, hostConfigExisted: existed, loginItemRegistered: login, systemAgent: system)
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
    // A new install saves off, so host.json created later (Settings) never reads as an upgrade.
    let next = initial(saved: initial().on, existed: true)
    check(!next.on && next.source == .saved, "second launch after a new install stays off")
    check(AllowControl.describe(initial()).contains("off"), "described: \(AllowControl.describe(initial()))")

    // How the app starts.
    check(AppLaunch.mode(launchd: true, allowControl: true) == .background, "launchd + on: background, menu bar only")
    check(AppLaunch.mode(launchd: true, allowControl: false) == .removeLoginItem, "launchd + off: remove the login item and exit")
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
