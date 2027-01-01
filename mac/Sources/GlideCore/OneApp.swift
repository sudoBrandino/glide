import Foundation

/// Glide.app: one Mac app for controlling other computers and, while "Allow this computer to be
/// controlled" is on, for being controlled (docs/design/ONE_APP.md). The decisions the app makes
/// about that switch, its windows and its sessions live here, without side effects, so
/// glide-selftest and the unit tests can check every case.
public enum GlideAppBundle {
    /// The app's file name since 0.8 (`/Applications/Glide.app`).
    public static let fileName = "Glide.app"
    /// The host app of earlier releases, replaced by Glide.app on upgrade (same bundle id).
    public static let legacyHostFileName = "Glide Host.app"
    /// The standalone Mac viewer of earlier releases (bundle id dev.brandino.glide.viewer),
    /// retired: Glide.app does both.
    public static let retiredViewerFileName = "Glide Viewer.app"
    /// The bundle's executable, and the names that run the same binary (symlinks next to it in
    /// Contents/MacOS, so LaunchAgents, Homebrew links and scripts of earlier releases keep working).
    public static let executable = "Glide"
    public static let hostCommand = "glide-host"
    public static let viewerCommand = "glide-viewer"

    /// What a command line asks for, from the name it was started under: `glide-viewer` takes the
    /// viewer's options (`glide-viewer HOST`, `--forget`), every other name the host's
    /// (`glide-host --pair`, `--version`, `--login-item`, …). With no options both open the app.
    public enum Command: Equatable { case host, viewer }

    public static func command(argv0: String) -> Command {
        (argv0 as NSString).lastPathComponent == viewerCommand ? .viewer : .host
    }

    /// The binaries in `app`/Contents/MacOS that start this app: the executable and the host
    /// symlink (LaunchAgents written by install.sh of earlier releases start `glide-host`).
    public static func startsApp(program: String, app: String) -> Bool {
        [executable, hostCommand].contains { HostInstance.samePath(program, (app as NSString).appendingPathComponent("Contents/MacOS/\($0)")) }
    }

    /// Where an upgrade puts the app: `Glide.app` next to the installed copy (`Glide Host.app` or
    /// `Glide.app`), keeping its folder.
    public static func upgradedPath(existing: String) -> String {
        ((existing as NSString).deletingLastPathComponent as NSString).appendingPathComponent(fileName)
    }

    /// A program path inside an app bundle (`…/X.app/Contents/MacOS/y`) → the bundle (`…/X.app`).
    public static func appPath(ofProgram program: String) -> String? {
        let parts = (program as NSString).pathComponents
        guard let i = parts.lastIndex(where: { $0.hasSuffix(".app") }), i + 2 < parts.count,
              parts[i + 1] == "Contents", parts[i + 2] == "MacOS" else { return nil }
        return NSString.path(withComponents: Array(parts[...i]))
    }

    /// Started through a link outside the app (Homebrew's /opt/homebrew/bin/glide-viewer → …/Glide.app/
    /// Contents/MacOS/glide-viewer), `Bundle.main` is the link's folder: no bundle id, no Info.plist,
    /// and the one-Glide check would be skipped. The same command inside the app, to run instead
    /// (exec), or nil when `currentExecutable` (the path the process was started as) already is in
    /// an app or `resolvedExecutable` (every link followed) isn't.
    public static func inAppCommand(resolvedExecutable: String, invokedAs argv0: String, currentExecutable: String) -> String? {
        guard appPath(ofProgram: currentExecutable) == nil, let app = appPath(ofProgram: resolvedExecutable) else { return nil }
        let name = (argv0 as NSString).lastPathComponent
        let command = [executable, hostCommand, viewerCommand].contains(name) ? name : executable
        return (app as NSString).appendingPathComponent("Contents/MacOS/\(command)")
    }

    /// May an install replace (or an uninstall delete) the app at a Glide path (`Glide.app`, or
    /// `Glide Host.app` of earlier releases)? Only when it is Glide: its bundle id is this app's
    /// (`bundleID`) or an earlier one. "Glide.app" is a common name; another app called that is
    /// never touched. `existingBundleID` nil: no readable Info.plist (refused too).
    public static func mayReplace(existingBundleID: String?, bundleID: String, earlierIDs: [String] = HostInstance.legacyBundleIDs) -> Bool {
        guard let id = existingBundleID, !id.isEmpty else { return false }
        return id == bundleID || earlierIDs.contains(id)
    }
}

/// `glide-viewer` from a terminal (or Homebrew's link to it). It must never host: macOS would
/// attribute Screen Recording and Accessibility to the terminal, not to Glide.
public enum ViewerLaunch {
    public enum Action: Equatable, Sendable {
        /// Glide runs: hand it the connection (or show its window) and exit.
        case handToRunning
        /// Glide doesn't run: start Glide.app through Launch Services with the connection, and exit.
        case openApp
        /// No app to start (a bare `swift build` binary), or the running Glide can't take it (a
        /// Glide Host before 0.8 has no viewer): run the session in this process, never hosting.
        case viewerOnly
    }

    /// `running`: a Glide answers on the control socket. `inApp`: this binary is inside Glide.app.
    public static func decide(running: Bool, inApp: Bool) -> Action {
        if running { return .handToRunning }
        return inApp ? .openApp : .viewerOnly
    }

    /// The running Glide's reply to the hand-over: nil when it took it; otherwise whether to run
    /// the session here instead (it has no viewer: an earlier release, or it went away) or to fail.
    public enum Refusal: Equatable, Sendable { case runHere, fail(String) }

    public static func refusal(reply: String?) -> Refusal? {
        guard let reply else { return .runHere }
        if reply == "ok" { return nil }
        if reply.hasPrefix("error unknown") { return .runHere }
        return .fail(reply)
    }
}

/// "Allow this computer to be controlled": off for a new install, on after an upgrade when this
/// Mac was already being controlled. Saved as host.json `allowControl`.
public enum AllowControl {
    public enum Source: Equatable, Sendable {
        /// host.json `allowControl`.
        case saved
        /// Not saved yet; host.json existed before this launch (Glide Host ran on this Mac).
        case upgradeHostConfig
        /// Not saved yet; a LaunchAgent or login item starts Glide at login.
        case upgradeLoginItem
        /// The organization's .pkg put a LaunchAgent in /Library/LaunchAgents: on for every user,
        /// and it can't be turned off here (docs/DEPLOYMENT.md).
        case systemAgent
        /// host.json is there but can't be read, so what was saved isn't known.
        case unreadable
        /// Nothing says this Mac was controlled before.
        case newInstall
    }

    public struct State: Equatable, Sendable {
        public var on: Bool
        /// The switch can't be changed in the app.
        public var locked: Bool
        public var source: Source
        /// Write `on` to host.json now (it wasn't saved, or the system agent forces it).
        public var save: Bool
        public init(on: Bool, locked: Bool, source: Source, save: Bool) {
            self.on = on; self.locked = locked; self.source = source; self.save = save
        }
    }

    /// The switch at launch. `saved`: host.json `allowControl`. `hostConfigExisted`: host.json was
    /// there before anything in this launch could create it. `loginItemRegistered`: install.sh's
    /// LaunchAgent, the app's own login item (on or awaiting approval) or a loaded job with the
    /// app's label. `systemAgent`: /Library/LaunchAgents/<bundle id>.plist exists.
    /// An upgrade never turns hosting off by itself, and a new install never turns it on.
    /// `unreadable`: host.json is damaged. It may say off, so that isn't an upgrade: off until it's repaired.
    public static func initial(saved: Bool?, unreadable: Bool = false, hostConfigExisted: Bool, loginItemRegistered: Bool, systemAgent: Bool) -> State {
        if systemAgent { return State(on: true, locked: true, source: .systemAgent, save: saved != true) }
        if unreadable { return State(on: false, locked: false, source: .unreadable, save: false) }
        if let saved { return State(on: saved, locked: false, source: .saved, save: false) }
        if hostConfigExisted { return State(on: true, locked: false, source: .upgradeHostConfig, save: true) }
        if loginItemRegistered { return State(on: true, locked: false, source: .upgradeLoginItem, save: true) }
        // Saved as off too: host.json may be created later (Settings), and must not read as an upgrade.
        return State(on: false, locked: false, source: .newInstall, save: true)
    }

    /// What to log about the initial state.
    public static func describe(_ s: State) -> String {
        switch s.source {
        case .saved: return "allow control: \(s.on ? "on" : "off")"
        case .upgradeHostConfig: return "allow control: on (upgrade: host.json was already there; saved)"
        case .upgradeLoginItem: return "allow control: on (upgrade: Glide was starting at login; saved)"
        case .systemAgent: return "allow control: on (your organization's installer starts Glide at login for every user)"
        case .unreadable: return "allow control: off (host.json can't be read; nothing saved)"
        case .newInstall: return "allow control: off (new install; saved)"
        }
    }
}

/// How the app starts.
public enum AppLaunch {
    public enum Mode: Equatable, Sendable {
        /// Started by launchd (login item / LaunchAgent) with the switch on: host in the background,
        /// menu-bar icon only, no window.
        case background
        /// Started by launchd with the switch off: that job shouldn't exist. Remove it and exit.
        case removeLoginItem
        /// Opened by hand (Finder, Dock, `open`, a terminal): the computer list, plus hosting if
        /// the switch is on. Also at login while host.json can't be read: the login item stays for after the repair.
        case window
    }

    public static func mode(launchd: Bool, allowControl: Bool, unreadable: Bool = false) -> Mode {
        guard launchd, !unreadable || allowControl else { return .window }
        return allowControl ? .background : .removeLoginItem
    }
}

/// Dock icon or menu bar only, from the switch and the windows that are open.
public enum AppPresence: Equatable, Sendable {
    /// A Dock icon, ⌘Tab and keyboard focus: a window (computer list, a session, Settings) is open.
    case regular
    /// Menu-bar icon only: the switch is on and every window is closed.
    case accessory
    /// Nothing open and nothing to host: Glide isn't running at all (docs/design/ONE_APP.md).
    case quit

    /// `openWindows` counts visible windows (sessions included) after the change; `busy`: something
    /// must finish first (an install, a pairing prompt), so the app never quits under it.
    public static func decide(hostingOn: Bool, openWindows: Int, busy: Bool = false) -> AppPresence {
        if openWindows > 0 { return .regular }
        if hostingOn || busy { return .accessory }
        return .quit
    }

    /// The menu-bar icon shows only while hosting is on.
    public static func showsStatusItem(hostingOn: Bool) -> Bool { hostingOn }
}

/// The viewer sessions running in the app, one window each. A computer that already has a
/// session isn't opened twice: its window comes to the front instead.
public struct SessionList<Session: AnyObject> {
    public private(set) var entries: [(key: String, session: Session)] = []

    public init() {}

    public var sessions: [Session] { entries.map(\.session) }
    public var isEmpty: Bool { entries.isEmpty }
    public var count: Int { entries.count }

    public func session(for key: String) -> Session? { entries.first { $0.key == key }?.session }

    public func contains(_ s: Session) -> Bool { entries.contains { $0.session === s } }

    /// Adds `s` under `key`; false (nothing added) when that computer already has a session.
    @discardableResult
    public mutating func add(_ s: Session, key: String) -> Bool {
        guard session(for: key) == nil, !contains(s) else { return false }
        entries.append((key, s))
        return true
    }

    /// Removes `s`; false if it wasn't in the list (a session that ended twice, or was replaced).
    @discardableResult
    public mutating func remove(_ s: Session) -> Bool {
        guard let i = entries.firstIndex(where: { $0.session === s }) else { return false }
        entries.remove(at: i)
        return true
    }

    /// The session menu commands (Disconnect, Reconnect, Full Screen…) act on: the one whose
    /// window is key, else main, else the most recently opened.
    public func active(isKey: (Session) -> Bool, isMain: (Session) -> Bool) -> Session? {
        entries.first { isKey($0.session) }?.session ?? entries.first { isMain($0.session) }?.session ?? entries.last?.session
    }

    /// The key a session is listed under: the saved connection, else the address's pin key; a
    /// Glide Cloud host by its id.
    public static func key(connectionID: String?, pinKey: String) -> String {
        connectionID.map { "connection:\($0)" } ?? "target:\(pinKey)"
    }

    public static func cloudKey(hostID: String) -> String { "cloud:\(hostID)" }
}
