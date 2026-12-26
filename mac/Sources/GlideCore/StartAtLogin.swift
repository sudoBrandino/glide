import Foundation

/// Will macOS start Glide at the next login? A LaunchAgent's plist being there doesn't say: macOS
/// keeps its own record of every login item (System Settings → General → Login Items) and starts
/// only what is on in it. That record can be off although nobody turned it off: install.sh of 0.5.0
/// to 0.9.6 did that to its own LaunchAgent, and then the Mac couldn't be reached after a restart.
///
/// Glide only shows this. Writing the plist again doesn't reliably turn the item on while the
/// program is the same (seen on macOS 27); installing the next version does.
///
/// The app's own login item can be refused too ("Operation not permitted"): the switch went off,
/// which deleted the install script's LaunchAgent and turned its record off, and until macOS has
/// cleaned up that record it won't replace it (seen on macOS 26, for one to a few minutes). Glide
/// tries that again by itself (`triesAgain`).
public enum StartAtLogin {
    /// macOS's own record of a login item.
    public enum Record: Equatable, Sendable {
        case on
        /// Off, without the user having chosen it (SMAppService.Status.notRegistered).
        case off
        /// Turned off in System Settings, or not approved there yet (requiresApproval). Never
        /// changed by Glide.
        case turnedOffByUser
        /// macOS doesn't say (notFound).
        case unknown
    }

    public enum Item: Equatable, Sendable {
        /// The app's own login item (SMAppService).
        case on
        /// The install script's LaunchAgent (~/Library/LaunchAgents) starts this app.
        case onViaScript
        /// Turned off in System Settings, or not approved there yet.
        case needsApproval
        /// The LaunchAgent is there, but macOS has it off without the user having turned it off, so
        /// it won't start Glide at login.
        case notStarting
        case off
        /// An organization's installer put a system-wide LaunchAgent in /Library/LaunchAgents
        /// (same label): it starts Glide at login for every user, and the app must not
        /// register its own login item next to it.
        case managed

        /// macOS starts Glide at the next login. Worth a warning when it doesn't while this Mac may
        /// be controlled: after a restart nobody could reach it.
        public var startsGlide: Bool { self == .on || self == .onViaScript || self == .managed }
    }

    /// The app's own login item, from both of its labels (`ownLabel`). Turned off by the user under the
    /// earlier one, it stays off.
    public static func own(now: Record, earlier: Record) -> Record {
        if now == .on || now == .turnedOffByUser { return now }
        return earlier == .on || earlier == .turnedOffByUser ? earlier : now
    }

    /// `systemAgent`, `scriptAgent`: nil when that plist isn't there. A LaunchAgent wins over the
    /// app's own login item: macOS can report the login item as enabled because of that very plist
    /// (the earlier label is the same), and it is what launchd actually loads. When macOS doesn't say,
    /// the plist counts.
    public static func item(systemAgent: Record?, scriptAgent: Record?, own: Record) -> Item {
        if let agent = systemAgent ?? scriptAgent {
            switch agent {
            case .on, .unknown: return systemAgent != nil ? .managed : .onViaScript
            case .turnedOffByUser: return .needsApproval
            case .off: return .notStarting
            }
        }
        switch own {
        case .on: return .on
        case .turnedOffByUser: return .needsApproval
        case .off, .unknown: return .off
        }
    }

    /// Register the app's own login item again? Only after macOS refused it (`refused`): an item that
    /// is off for another reason, or that the user turned off, stays off. Not while Glide is in use:
    /// launchd starts the login item at once, and it takes over from the Glide that is open.
    public static func triesAgain(allowed: Bool, refused: Bool, item: Item, inUse: Bool) -> Bool {
        allowed && refused && item == .off && !inUse
    }

    // MARK: After an update

    // macOS stores with each entry which program it may start: up to 0.9 exactly the build that was
    // there, from 1.0 on every Glide of the same Apple developer team. A program that doesn't fit is
    // killed as it starts ("Launch Constraint Violation"), at the next login too, while the entry still
    // says "enabled". So whether Glide starts is read from launchd, never from the entry.
    //
    // - A LaunchAgent: macOS reads it again, with the new program, when its file is written again.
    // - The app's own item: registering takes the old entry as it was, also after waiting and with another
    //   file. Only the start that fails makes macOS store the new program, and people see "Glide quit
    //   unexpectedly" for it. macOS finds the entry by its label, so 1.0 has a label of its own
    //   (`ownLabel`): the entry is new, and the first start works (measured on macOS 27.3.1).
    // - Both (install.sh wrote its LaunchAgent while the app's own item was on, under the same label up to
    //   0.9): the own item stays in charge at login, and writing the file again doesn't renew it. Until the
    //   next login macOS shows nothing of that. So with another build, opened by hand, the file goes away
    //   and the own item takes over, under the new label.

    /// launchd's label of the app's own login item. The bundle id was it up to 0.9.
    public static func ownLabel(bundleID: String) -> String { "\(bundleID).login" }

    /// What launchd has under Glide's labels.
    public enum Job: Equatable, Sendable {
        case none
        case running
        /// macOS didn't let it start.
        case refused
        /// Loaded, and neither: it's about to start, say.
        case waiting
    }

    /// `print`: what `launchctl print` said; nil when there is no such job.
    public static func job(_ print: String?) -> Job {
        guard let print else { return .none }
        let lines = Set(print.split(separator: "\n").map { $0.trimmingCharacters(in: .whitespaces) })
        if lines.contains("state = running") { return .running }
        // 78, EX_CONFIG: launchd couldn't start the program.
        let refused = lines.contains("job state = spawn failed") || lines.contains { $0.hasPrefix("last exit code = 78") }
        return refused ? .refused : .waiting
    }

    public enum Renewal: Equatable, Sendable {
        case nothing
        /// Write the LaunchAgent's file again.
        case rewrite
        /// The same, and let launchd start Glide from it.
        case rewriteAndStart
        /// Take the LaunchAgent's file away and register the app's own item. When macOS refuses that,
        /// the file comes back: `rewriteAndStart`.
        case ownItemElseRewrite
        /// Turn the app's own item off and on.
        case register
    }

    /// What this Glide has to do so that macOS starts it at the next login.
    /// `byLaunchd`: launchd started this copy. `agentIsOlder`: the LaunchAgent's file is older than the
    /// program, so macOS hasn't looked at this program yet.
    public static func renewal(item: Item, byLaunchd: Bool, job: Job, agentIsOlder: Bool) -> Renewal {
        switch item {
        // Turned off in System Settings stays off; the organization's LaunchAgent belongs to its installer.
        case .needsApproval, .managed, .off: return .nothing
        case .on:
            // launchd started this very program: it fits.
            return !byLaunchd && (job == .none || job == .refused) ? .register : .nothing
        case .onViaScript, .notStarting:
            if byLaunchd || job == .running || job == .waiting { return agentIsOlder ? .rewrite : .nothing }
            // Not older, but refused: written for this program already, and macOS has renewed its entry
            // when that start failed.
            if item == .onViaScript { return agentIsOlder ? .ownItemElseRewrite : job == .refused ? .rewriteAndStart : .nothing }
            return agentIsOlder ? .rewriteAndStart : .nothing
        }
    }

    /// Seconds until Glide looks whether launchd could start it, after each time it registered its own
    /// item. When even the last one was refused, it writes a LaunchAgent instead.
    public static let looksAfter: [Double] = [5, 15, 60]

    /// The LaunchAgent install.sh writes (install_files there).
    public static func agent(label: String, program: String, log: String) -> [String: Any] {
        ["Label": label, "ProgramArguments": [program], "RunAtLoad": true, "KeepAlive": ["PathState": [program: true]],
         "ThrottleInterval": 5, "ProcessType": "Interactive", "LimitLoadToSessionType": "Aqua",
         "StandardOutPath": log, "StandardErrorPath": log]
    }

    /// What macOS says, for the log: people who can't reach their Mac after a restart send that.
    /// The parameters are those of `item`.
    public static func summary(systemAgent: Record?, scriptAgent: Record?, own: Record) -> String {
        let what = systemAgent != nil ? "the organization's LaunchAgent" : scriptAgent != nil ? "the install script's LaunchAgent" : "the app's own login item"
        switch systemAgent ?? scriptAgent ?? own {
        case .on: return "on (\(what))"
        case .off: return "off in macOS's own record (\(what))"
        case .turnedOffByUser: return "turned off in System Settings, or not allowed there yet (\(what))"
        case .unknown: return "unknown, macOS doesn't say (\(what))"
        }
    }
}
