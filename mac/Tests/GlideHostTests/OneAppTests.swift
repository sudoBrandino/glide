import Foundation
import GlideCore
import Testing
@testable import glide_host

// MARK: One app (docs/design/ONE_APP.md, Phase 3)

/// Pure decisions only: nothing here starts hosting, touches host.json, the login item or a window.
/// glide-selftest (OneAppTests.swift there) covers the same types; these add the argument tables
/// and the control-socket handoff of viewer options.
@Suite struct OneAppTests {
    /// Opened from the disk image: move, replace another version, or open the one that was dragged over before.
    @Test func openedFromTheDiskImage() {
        typealias Installed = HostInstance.Installed
        let new = "1.0.0 (abc1234)"
        func app(_ version: String, own: Bool = false, replaceable: Bool = true, opensInPlace: Bool = true) -> Installed {
            .init(path: (own ? "/Users/me" : "") + "/Applications/Glide.app", version: version, replaceable: replaceable, opensInPlace: opensInPlace)
        }
        func offer(_ installed: Installed...) -> HostInstance.MoveOffer { HostInstance.moveOffer(version: new, installed: installed) }
        #expect(offer() == .move(beside: nil))
        #expect(offer(app("0.9.7")) == .replace(app("0.9.7")))
        #expect(offer(app(new)) == .openInstalled(app(new)))
        // macOS would run that copy from somewhere else again, and it would come back here: put in place anew.
        #expect(offer(app(new, opensInPlace: false)) == .replace(app(new, opensInPlace: false)))
        // Without administrator rights: the administrator's is opened if it is this version. Otherwise the user's own
        // folder, where an older one is replaced.
        let theirs = app(new, replaceable: false), older = app("0.9.7", replaceable: false)
        #expect(offer(theirs) == .openInstalled(theirs))
        #expect(offer(theirs, app("0.9.7", own: true)) == .openInstalled(theirs))
        #expect(offer(older) == .move(beside: older))
        #expect(offer(older, app("0.9.6", own: true)) == .replace(app("0.9.6", own: true)))
        #expect(offer(older, app(new, own: true)) == .openInstalled(app(new, own: true)))

        // It runs from Applications: shown, not replaced by itself. Another version still offers to replace.
        let running = HostInstance.parse(HostInstance.reply(version: "1.0.0 (abc1234)", agent: false, path: "/Applications/Glide.app"))
        let opened = { HostInstance.decide(launchd: false, answered: true, running: running, version: $0, path: "/Volumes/Glide/Glide.app", copyOf: $1) }
        #expect(opened("1.0.0 (abc1234)", true) == .showRunning)
        #expect(opened("1.0.0 (abc1234)", false) == .installer)
        #expect(opened("1.0.1 (abc1234)", true) == .installer)
        #expect(HostInstance.displayed(token: running?.version ?? "") == "1.0.0 (abc1234)")
        #expect(HostInstance.displayed(token: "0.9.7") == "0.9.7")

        #expect(HostInstance.opensInPlace(quarantine: nil))
        #expect(HostInstance.opensInPlace(quarantine: "0181;694e9b1c;Safari;4B0E"))
        #expect(HostInstance.opensInPlace(quarantine: "01c1;694e9b1c;Safari;4B0E"))
        #expect(!HostInstance.opensInPlace(quarantine: "0081;694e9b1c;Safari;4B0E"))
        #expect(!HostInstance.opensInPlace(quarantine: ""))
        // A test program is no app, and "/" is read-only on every Mac.
        #expect(!MoveToApplications.isNeeded)
        #expect(MoveToApplications.onReadOnlyVolume("/"))
        #expect(!MoveToApplications.onReadOnlyVolume(NSTemporaryDirectory()))
    }

    /// Replacing a running Glide asks first when that ends a session or stops files.
    @Test func replacingAsksBeforeSomethingEnds() {
        typealias Live = HostInstance.LiveSessions
        // As the installer hears it from the running one.
        let ends = { (l: Live) in HostInstance.parseSessions(HostInstance.sessionsReply(l))?.replacingEnds }
        #expect(ends(Live()) == nil)
        #expect(ends(Live(screen: .direct, hostFiles: true))?.contains("connected to this Mac is disconnected") == true)
        #expect(ends(Live(hostFiles: true))?.hasPrefix("Another computer is copying files") == true)
        #expect(ends(Live(session: true, viewerFiles: true)) == "Your open sessions with other computers are disconnected.")
        #expect(ends(Live(viewerFiles: true))?.hasPrefix("Files are being copied here") == true)
        #expect(ends(Live(hostFiles: true, session: true))?.contains("copying files") == true)
        // 0.9.7 knows no word for files.
        #expect(HostInstance.parseSessions("sessions host=direct viewer=none")?.replacingEnds?.contains("connected to this Mac") == true)
    }

    struct Launch: CustomTestStringConvertible, Sendable {
        let saved: Bool?, existed: Bool, login: Bool, system: Bool
        let on: Bool, locked: Bool, source: AllowControl.Source, save: Bool
        var testDescription: String { "saved \(saved.map(String.init) ?? "nil") host.json \(existed) login \(login) system \(system)" }
    }

    /// "Allow this computer to be controlled" at launch: new installs off, upgrades of a Mac that
    /// hosted on, a saved choice wins over both, the organization's system agent over everything.
    static let launches: [Launch] = [
        .init(saved: nil, existed: false, login: false, system: false, on: false, locked: false, source: .newInstall, save: true),
        .init(saved: nil, existed: true, login: false, system: false, on: true, locked: false, source: .upgradeHostConfig, save: true),
        .init(saved: nil, existed: false, login: true, system: false, on: true, locked: false, source: .upgradeLoginItem, save: true),
        .init(saved: nil, existed: true, login: true, system: false, on: true, locked: false, source: .upgradeHostConfig, save: true),
        .init(saved: false, existed: true, login: true, system: false, on: false, locked: false, source: .saved, save: false),
        .init(saved: true, existed: false, login: false, system: false, on: true, locked: false, source: .saved, save: false),
        .init(saved: false, existed: false, login: false, system: true, on: true, locked: true, source: .systemAgent, save: true),
        .init(saved: true, existed: true, login: true, system: true, on: true, locked: true, source: .systemAgent, save: false),
    ]

    @Test(arguments: launches)
    func allowControlAtLaunch(_ c: Launch) {
        let s = AllowControl.initial(saved: c.saved, hostConfigExisted: c.existed, loginItemRegistered: c.login, systemAgent: c.system)
        #expect(s == AllowControl.State(on: c.on, locked: c.locked, source: c.source, save: c.save))
    }

    @Test func newInstallStaysOffOnceHostConfigExists() {
        // The first launch saves off, so a host.json that Settings writes later never reads as an upgrade.
        let first = AllowControl.initial(saved: nil, hostConfigExisted: false, loginItemRegistered: false, systemAgent: false)
        let second = AllowControl.initial(saved: first.on, hostConfigExisted: true, loginItemRegistered: false, systemAgent: false)
        #expect(!second.on && second.source == .saved && !second.save)
    }

    @Test func launchMode() {
        #expect(AppLaunch.mode(launchd: true, allowControl: true) == .background)
        #expect(AppLaunch.mode(launchd: true, allowControl: false) == .removeLoginItem)
        #expect(AppLaunch.mode(launchd: false, allowControl: true) == .window)
        #expect(AppLaunch.mode(launchd: false, allowControl: false) == .window)
    }

    @Test(arguments: [
        (false, 0, false, AppPresence.quit), (false, 0, true, .accessory), (true, 0, false, .accessory),
        (false, 1, false, .regular), (true, 3, false, .regular), (true, 0, true, .accessory),
    ])
    func activationPolicy(hostingOn: Bool, windows: Int, busy: Bool, expected: AppPresence) {
        #expect(AppPresence.decide(hostingOn: hostingOn, openWindows: windows, busy: busy) == expected)
    }

    @Test func statusItemOnlyWhileHosting() {
        #expect(AppPresence.showsStatusItem(hostingOn: true))
        #expect(!AppPresence.showsStatusItem(hostingOn: false))
    }

    final class FakeSession {}

    @Test func sessionListOnePerComputer() {
        var list = SessionList<FakeSession>()
        let a = FakeSession(), b = FakeSession(), again = FakeSession()
        let ka = SessionList<FakeSession>.key(connectionID: "abc", pinKey: "10.0.0.5:7421")
        let kb = SessionList<FakeSession>.key(connectionID: nil, pinKey: "10.0.0.6:7421")
        let addedA = list.add(a, key: ka), addedB = list.add(b, key: kb)
        #expect(addedA && addedB && list.count == 2)
        let addedAgain = list.add(again, key: ka)
        #expect(!addedAgain && list.session(for: ka) === a, "the same computer brings its window forward")
        #expect(list.active(isKey: { $0 === a }, isMain: { $0 === b }) === a)
        #expect(list.active(isKey: { _ in false }, isMain: { _ in false }) === b, "no key or main window: the newest")
        let removed = list.remove(a), removedTwice = list.remove(a)
        #expect(removed && !removedTwice && list.count == 1)
        let reopened = list.add(again, key: ka)
        #expect(reopened, "reopened after its session ended")
        #expect(SessionList<FakeSession>.cloudKey(hostID: "h1") != SessionList<FakeSession>.key(connectionID: "h1", pinKey: "h1"))
    }

    @Test func commandNames() {
        #expect(GlideAppBundle.command(argv0: "/Applications/Glide.app/Contents/MacOS/Glide") == .host)
        #expect(GlideAppBundle.command(argv0: "/Applications/Glide.app/Contents/MacOS/glide-host") == .host)
        #expect(GlideAppBundle.command(argv0: "/opt/homebrew/bin/glide-viewer") == .viewer)
        #expect(GlideAppBundle.upgradedPath(existing: "/Applications/Glide Host.app") == "/Applications/Glide.app")
    }

    @Test func viewerOptionsHandoff() throws {
        var o = ViewerOptions(target: "gaming-pc:7421")
        o.pair = true
        o.fullscreen = true
        let line = try #require(o.command)
        #expect(line.hasPrefix("open-viewer ") && !line.dropFirst("open-viewer ".count).contains(" ") && !line.contains("\n"))
        #expect(ViewerOptions(command: line) == o)
        #expect(ViewerOptions(command: "open-viewer not-base64!") == nil)
        #expect(ViewerOptions(command: "open-viewer " + Data("{}".utf8).base64EncodedString()) == nil, "missing keys: rejected")
        #expect(ViewerOptions(command: "show-setup") == nil)
    }

    @Test func homebrewLinkRunsInsideTheApp() {
        let app = "/Applications/Glide.app"
        #expect(GlideAppBundle.inAppCommand(resolvedExecutable: app + "/Contents/MacOS/Glide", invokedAs: "/opt/homebrew/bin/glide-viewer",
                                            currentExecutable: "/opt/homebrew/bin/glide-viewer") == app + "/Contents/MacOS/glide-viewer")
        #expect(GlideAppBundle.inAppCommand(resolvedExecutable: app + "/Contents/MacOS/Glide", invokedAs: "glide-viewer",
                                            currentExecutable: app + "/Contents/MacOS/glide-viewer") == nil)
    }

    @Test func onlyGlideIsReplaced() {
        #expect(GlideAppBundle.mayReplace(existingBundleID: "dev.brandino.glide.host", bundleID: "dev.brandino.glide.host"))
        #expect(!GlideAppBundle.mayReplace(existingBundleID: "com.example.Glide", bundleID: "dev.brandino.glide.host"))
        #expect(!GlideAppBundle.mayReplace(existingBundleID: nil, bundleID: "dev.brandino.glide.host"))
    }

    @Test func viewerCommandNeverHosts() {
        #expect(ViewerLaunch.decide(running: false, inApp: true) == .openApp)
        #expect(ViewerLaunch.decide(running: false, inApp: false) == .viewerOnly)
        #expect(ViewerLaunch.decide(running: true, inApp: false) == .handToRunning)
        #expect(ViewerLaunch.refusal(reply: "error unknown command") == .runHere)
    }

    @Test func viewerCommandLine() {
        let o = ViewerCLI.parse(["gaming-pc", "--pair", "--no-remap", "--fullscreen", "--no-tailscale"])
        #expect(o.target == "gaming-pc" && o.pair && o.noRemap && o.fullscreen && o.noTailscale && !o.tailscale)
        #expect(ViewerCLI.parse([]) == ViewerOptions())
    }
}
