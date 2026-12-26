import Foundation

/// The decisions behind "one Glide Host per user" and installing over a running host
/// (glide-host Instance.swift), without side effects so glide-selftest can check every case.
public enum HostInstance {
    /// The launchd job label from `XPC_SERVICE_NAME`, when a login item or LaunchAgent started this
    /// process (launchd's KeepAlive then restarts it after it exits). An app opened from Finder,
    /// the Dock or `open` also has the variable, but as "application.<bundle id>.<n>.<n>" (Launch
    /// Services): that is not a job launchd restarts, so it doesn't count. "0" means none.
    public static func launchdLabel(xpcServiceName: String?) -> String? {
        guard let v = xpcServiceName, !v.isEmpty, v != "0", !v.hasPrefix("application.") else { return nil }
        return v
    }

    /// A running host's answer to `instance` on the control socket.
    public struct Info: Equatable {
        public var version: String
        /// Started by launchd (login item or LaunchAgent).
        public var agent: Bool
        public var path: String
        public init(version: String, agent: Bool, path: String) {
            self.version = version; self.agent = agent; self.path = path
        }
    }

    /// The version as one word: `GlideVersion.display` is "0.3.0 (abc1234)" in an app bundle, and
    /// the reply's fields are separated by spaces.
    public static func versionToken(_ display: String) -> String {
        display.replacingOccurrences(of: " (", with: "+").replacingOccurrences(of: ")", with: "")
            .replacingOccurrences(of: " ", with: "+")
    }

    /// The one word as people read it: "0.3.0+abc1234" is "0.3.0 (abc1234)".
    public static func displayed(token: String) -> String {
        guard let plus = token.firstIndex(of: "+") else { return token }
        return "\(token[..<plus]) (\(token[token.index(after: plus)...]))"
    }

    /// "instance <version> <agent 0|1> <path>" (the path may contain spaces; it comes last).
    public static func reply(version: String, agent: Bool, path: String) -> String {
        "instance \(versionToken(version)) \(agent ? 1 : 0) \(path)"
    }

    /// nil for anything else, e.g. "error unknown command" from hosts before 0.3.
    public static func parse(_ reply: String) -> Info? {
        let p = reply.split(separator: " ", maxSplits: 3, omittingEmptySubsequences: false).map(String.init)
        guard p.count == 4, p[0] == "instance", p[2] == "0" || p[2] == "1", !p[3].isEmpty else { return nil }
        return Info(version: p[1], agent: p[2] == "1", path: p[3])
    }

    /// Live host session kind reported by the control socket's `sessions` command (#104).
    public enum HostSession: String, Equatable, Sendable {
        case none, direct, cloud
    }

    /// What runs in Glide and would be interrupted if it stopped now: the one answer to "is Glide in use". The
    /// running Glide fills it in (`Instance.live`), for itself and for whoever asks on `control.sock` (`sessions`).
    /// A new kind of connection gets a field here and counts in `host` or `viewer`, and with that everywhere.
    ///
    /// Files count while they are on their way. A connection for files that is only open doesn't: nothing is lost
    /// with it, and it can stay open for days.
    public struct LiveSessions: Equatable, Sendable {
        /// Another computer has this Mac's screen.
        public var screen: HostSession
        /// Files are on their way between another computer that is connected to this Mac and this Mac.
        public var hostFiles: Bool
        /// A session with another computer is open here.
        public var session: Bool
        /// Files are on their way in a window here that shows only another computer's files.
        public var viewerFiles: Bool

        public init(screen: HostSession = .none, hostFiles: Bool = false, session: Bool = false, viewerFiles: Bool = false) {
            self.screen = screen; self.hostFiles = hostFiles; self.session = session; self.viewerFiles = viewerFiles
        }
        public init(host: HostSession, viewer: Bool) { self.init(screen: host, session: viewer) }

        /// Another computer uses this Mac. `direct` also stands for one that only copies files: installers of
        /// earlier versions know no other word.
        public var host: HostSession { screen == .none && hostFiles ? .direct : screen }
        /// This Mac uses another computer.
        public var viewer: Bool { session || viewerFiles }
        public var any: Bool { host != .none || viewer }

        /// `host` or `viewer` is there for files alone.
        public var hostOnlyFiles: Bool { screen == .none && hostFiles }
        public var viewerOnlyFiles: Bool { !session && viewerFiles }

        /// Glide's login item must wait before it takes over from this copy. It needn't for a computer that has the
        /// screen: that one connects again by itself within seconds. The rest would be over.
        public var delaysHandoff: Bool { viewer || hostFiles }

        /// What turning off "Allow this computer to be controlled" interrupts, to ask first; nil: nothing.
        public var turningOffEnds: String? {
            guard host != .none else { return nil }
            return hostOnlyFiles ? "Another computer is copying files from or to this Mac. That stops, and has to start again."
                : "The computer connected to this Mac is disconnected."
        }

        /// What replacing the running Glide interrupts, to ask first; nil: nothing.
        public var replacingEnds: String? {
            guard any else { return nil }
            var ends: [String] = []
            if hostOnlyFiles { ends.append("Another computer is copying files from or to this Mac. That stops, and has to start again.") }
            else if host != .none { ends.append("The computer connected to this Mac is disconnected. It can connect again when the new Glide runs.") }
            if viewerOnlyFiles { ends.append("Files are being copied here from or to another computer. That stops, and has to start again.") }
            else if viewer { ends.append("Your open sessions with other computers are disconnected.") }
            return ends.joined(separator: " ")
        }
    }

    /// "sessions host=<none|direct|cloud> viewer=<none|open>", and " files=<host|viewer|both>" for the sides that are
    /// in use for files alone. Installers before 1.0 don't look at that word.
    public static func sessionsReply(_ s: LiveSessions) -> String {
        let files = s.hostOnlyFiles ? (s.viewerOnlyFiles ? "both" : "host") : s.viewerOnlyFiles ? "viewer" : nil
        return "sessions host=\(s.host.rawValue) viewer=\(s.viewer ? "open" : "none")" + (files.map { " files=\($0)" } ?? "")
    }

    /// nil for anything else, e.g. "error unknown command" from hosts before 0.8.8.
    public static func parseSessions(_ reply: String) -> LiveSessions? {
        let p = reply.split(separator: " ")
        guard p.count >= 3, p[0] == "sessions" else { return nil }
        var host: HostSession?
        var viewer: Bool?
        var files = ""
        for tok in p.dropFirst() {
            if tok.hasPrefix("host=") {
                host = HostSession(rawValue: String(tok.dropFirst(5)))
            } else if tok == "viewer=open" {
                viewer = true
            } else if tok == "viewer=none" {
                viewer = false
            } else if tok.hasPrefix("files=") {
                files = String(tok.dropFirst(6))
            }
        }
        guard let h = host, let v = viewer else { return nil }
        let hostFiles = h == .direct && (files == "host" || files == "both"), viewerFiles = v && (files == "viewer" || files == "both")
        return LiveSessions(screen: hostFiles ? .none : h, hostFiles: hostFiles, session: v && !viewerFiles, viewerFiles: viewerFiles)
    }

    /// The same app: same version and the same bundle path.
    public static func isSameApp(_ i: Info, version: String, path: String) -> Bool {
        i.version == versionToken(version) && samePath(i.path, path)
    }

    public static func samePath(_ a: String, _ b: String) -> Bool {
        URL(fileURLWithPath: a).standardizedFileURL.path == URL(fileURLWithPath: b).standardizedFileURL.path
    }

    // MARK: Role at launch

    public enum Decision: Equatable {
        /// No host is running: run the server.
        case primary
        /// Started by launchd while a host opened by hand runs: ask it to hand over, then run.
        case askHandoff
        /// Started by launchd while another launchd job (or a host too old to say) runs: wait,
        /// then exit, so KeepAlive doesn't relaunch every few seconds.
        case waitThenExit
        /// Opened by hand while this same app runs: show its setup window and quit.
        case showRunning
        /// Opened by hand while another version or copy runs: offer to replace it (no server).
        /// When this copy already sits at the running host's path (dragged over it in
        /// Applications), installing just restarts into this version.
        case installer
    }

    /// `answered`: something listens on the control socket; `running`: its parsed reply. `copyOf`: the running
    /// one is installed and this one was opened from the disk image, so the same version is the same Glide.
    public static func decide(launchd: Bool, answered: Bool, running: Info?, version: String, path: String, copyOf: Bool = false) -> Decision {
        guard answered else { return .primary }
        if launchd { return running.map { $0.agent ? .waitThenExit : .askHandoff } ?? .waitThenExit }
        if let r = running, isSameApp(r, version: version, path: copyOf ? r.path : path) { return .showRunning }
        return .installer
    }

    // MARK: Install

    public enum InstallPlan: Equatable {
        /// Copy this app to the destination (moving what's there to the Trash), then start it.
        case copy
        /// This copy already is the destination, under a host still running the old version from
        /// the same path (the app was replaced on disk): stop that host and start this version.
        case restartInPlace
        /// This copy is the destination and no other host runs: nothing to do.
        case alreadyInstalled
    }

    public static func installPlan(destination: String, bundlePath: String, otherHostRunning: Bool) -> InstallPlan {
        guard samePath(destination, bundlePath) else { return .copy }
        return otherHostRunning ? .restartInPlace : .alreadyInstalled
    }

    /// What Glide offers when it is opened from its disk image or straight from a download.
    public enum MoveOffer: Equatable, Sendable {
        /// `beside`: a Glide in Applications that this user can't replace; this one goes to their own folder.
        case move(beside: Installed?)
        /// Another version than this one.
        case replace(Installed)
        /// This version is there already: dragged before the icon in the image was double-clicked, or put
        /// there by an administrator.
        case openInstalled(Installed)
    }

    /// A Glide in Applications, or in the user's own Applications folder.
    public struct Installed: Equatable, Sendable {
        public let path: String, version: String
        /// This user can replace it.
        public let replaceable: Bool
        /// macOS runs it where it is.
        public let opensInPlace: Bool

        public init(path: String, version: String, replaceable: Bool, opensInPlace: Bool) {
            (self.path, self.version, self.replaceable, self.opensInPlace) = (path, version, replaceable, opensInPlace)
        }
    }

    public static func moveOffer(version: String, installed: [Installed]) -> MoveOffer {
        if let same = installed.first(where: { $0.version == version && $0.opensInPlace }) { return .openInstalled(same) }
        if let old = installed.first(where: \.replaceable) { return .replace(old) }
        return .move(beside: installed.first)
    }

    /// macOS runs a quarantined app from a place of its own until the user has moved it in the Finder,
    /// which sets 0x0100 in the first field of com.apple.quarantine. Opening such a copy leads back here.
    public static func opensInPlace(quarantine: String?) -> Bool {
        guard let quarantine else { return true }
        return (quarantine.split(separator: ";").first.flatMap { Int($0, radix: 16) } ?? 0) & 0x0100 != 0
    }

    /// The install script's LaunchAgents (~/Library/LaunchAgents/*.glide.host.plist): keep the one
    /// that starts the installed copy under this app's label (it then starts the new version, at
    /// login and whenever the host exits); remove the others once the new copy is in place (an
    /// earlier bundle id, or another copy of the app, would keep starting an old host).
    public static func keepsAgent(label: String, program: String?, bundleID: String, installedApp: String) -> Bool {
        guard label == bundleID, let program else { return false }
        return GlideAppBundle.startsApp(program: program, app: installedApp)
    }

    /// install.sh's LaunchAgent under this app's label that starts `oldApp` (the `Glide Host.app`
    /// an upgrade to `Glide.app` replaces): rewritten to start the new copy instead of removed, so
    /// Glide keeps starting at login (docs/design/ONE_APP.md, Migration).
    public static func retargetsAgent(label: String, program: String?, bundleID: String, oldApp: String, installedApp: String) -> Bool {
        guard label == bundleID, let program, !samePath(oldApp, installedApp) else { return false }
        return GlideAppBundle.startsApp(program: program, app: oldApp)
    }

    /// `bundlePath` is in /Applications or `home`/Applications, directly or in a folder inside it.
    public static func isInApplications(_ bundlePath: String, home: String) -> Bool {
        let p = (bundlePath as NSString).standardizingPath
        return ["/Applications", (home as NSString).appendingPathComponent("Applications")].contains { root in
            p.hasPrefix(root + "/") && p.count > root.count + 1
        }
    }

    /// Bundle ids (= launchd labels) of earlier releases (install.sh's LEGACY_LABELS).
    public static let legacyBundleIDs = ["io.github.sudobrandino.glide.host"]

    /// An install script LaunchAgent of an earlier release that starts the installed copy: it is
    /// moved to this app's label (same plist, new label) instead of only being removed, so the
    /// host keeps starting at login after the bundle id changed. Not when this app already has its
    /// own LaunchAgent for that copy (`keepsAgent`).
    public static func migratesAgent(label: String, program: String?, bundleID: String, installedApp: String, alreadyKept: Bool) -> Bool {
        guard !alreadyKept, label != bundleID, legacyBundleIDs.contains(label), let program else { return false }
        return GlideAppBundle.startsApp(program: program, app: installedApp)
    }

    /// The plist a loaded job came from: `launchctl print`'s first `path = …` line.
    public static func launchctlPath(_ output: String) -> String? {
        for line in output.split(separator: "\n") {
            let t = line.trimmingCharacters(in: .whitespaces)
            if t.hasPrefix("path = ") { return String(t.dropFirst("path = ".count)) }
        }
        return nil
    }

    // MARK: Taking over

    /// What the installer sees on the control socket while the old host goes away.
    public enum Seen: Equatable {
        case nothing
        /// A host answers; nil when it's too old to say what it is.
        case host(Info?)
    }

    public enum Step: Equatable {
        case wait
        /// The old host ignored `quit` (too old to know it): terminate its process.
        case forceQuit
        /// The new version answers from the installed path (launchd started it): show its setup
        /// window and exit.
        case showNew
        /// Nothing runs and launchd isn't going to start the new version: open it.
        case openNew
        /// The old host is still running after being terminated.
        case fail
    }

    /// After the new version is in place and the old host was asked to quit. Feed it what the
    /// control socket shows every fraction of a second; every path ends with exactly one host:
    /// the new one launchd starts (`showNew`), the one this installer opens (`openNew`; a launchd
    /// job that starts later takes over from it with `handoff`), or the old one (`fail`).
    public struct Takeover {
        public let version: String
        public let installedPath: String
        /// A login item or LaunchAgent starts the installed copy (KeepAlive restarts the host after
        /// it quits; launchd waits ThrottleInterval, 5 s, between starts).
        public let launchdStartsIt: Bool
        public var quitGrace: Double = 4
        public var killGrace: Double = 4
        public var launchdGrace: Double = 7
        private var forcedAt: Double?
        private var goneSince: Double?
        /// The old host has gone (or was stopped before this started).
        private var oldGone: Bool
        private var otherSince: Double?

        /// `oldHostGone`: the old host was already stopped (copy install).
        public init(version: String, installedPath: String, launchdStartsIt: Bool, oldHostGone: Bool = false) {
            self.version = version; self.installedPath = installedPath; self.launchdStartsIt = launchdStartsIt
            oldGone = oldHostGone
        }

        /// `t`: seconds since `quit` was sent.
        public mutating func step(_ seen: Seen, at t: Double) -> Step {
            switch seen {
            case let .host(i?) where HostInstance.isSameApp(i, version: version, path: installedPath):
                return .showNew
            case .host where oldGone:
                // Started after the old host went: most likely the new one, which answers on the
                // socket a moment before it can say what it is; else another launchd job. Never
                // terminate it (launchd would only start it again); give up if it stays.
                goneSince = nil
                if otherSince == nil { otherSince = t }
                return t - otherSince! >= quitGrace + killGrace ? .fail : .wait
            case .host:
                if let f = forcedAt { return t - f >= killGrace ? .fail : .wait }
                if t >= quitGrace { forcedAt = t; return .forceQuit }
                return .wait
            case .nothing:
                oldGone = true
                otherSince = nil
                guard launchdStartsIt else { return .openNew }
                if goneSince == nil { goneSince = t }
                return t - goneSince! >= launchdGrace ? .openNew : .wait
            }
        }
    }
}
