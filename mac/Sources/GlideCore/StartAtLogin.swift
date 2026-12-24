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

    /// `systemAgent`, `scriptAgent`: nil when that plist isn't there. A LaunchAgent wins over the
    /// app's own login item: macOS can report the login item as enabled because of that very plist
    /// (same label), and it is what launchd actually loads. When macOS doesn't say, the plist counts.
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
