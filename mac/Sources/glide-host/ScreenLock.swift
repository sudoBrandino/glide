import CoreGraphics
import Foundation
import GlideCore

/// Whether this Mac is locked, or another user is at its screen (fast user switching).
enum ScreenLock {
    static var isLocked: Bool { isLocked(session) }
    /// nil: macOS doesn't say.
    static var answer: Bool? { session.map(isLocked) }
    /// For the viewer (PROTOCOL.md §3.7). nil: it can't be told.
    static var shows: HostScreenState? { shows(session) }

    static var session: [String: Any]? { CGSessionCopyCurrentDictionary() as? [String: Any] }

    /// `session`: what macOS says about this user's session. Without an answer it counts as locked, as
    /// for files on the other hosts: only they ask. The lock key isn't documented; macOS leaves it out
    /// while unlocked.
    ///
    /// macOS sets it as soon as a screen saver starts, not only after the delay from the settings (seen on
    /// macOS 27.3). So a Mac counts as locked too early rather than too late. `needsPassword` is exact.
    static func isLocked(_ session: [String: Any]?) -> Bool {
        guard let session else { return true }
        return session["CGSSessionScreenIsLocked"] as? Bool == true || session[kCGSessionOnConsoleKey as String] as? Bool == false
    }

    /// Locked, and nobody gets in without signing in. A screen saver alone isn't that until the delay from the
    /// settings is over: a click opens the desktop.
    ///
    /// The time isn't documented either. On macOS 27.3 it is when the password is due: with a delay of 5 minutes, 300
    /// seconds after a screen saver started, and at once after Lock Screen. Without it, locked is all that is known.
    /// A clock that is set back meanwhile makes a lock look like a screen saver: `PrivacyMachine.lockLimit` still holds.
    static func needsPassword(_ session: [String: Any]?, now: TimeInterval) -> Bool {
        guard isLocked(session) else { return false }
        guard session?[kCGSessionOnConsoleKey as String] as? Bool != false, let due = passwordDue(session) else { return true }
        return due <= now + 1  // whole seconds
    }

    static func passwordDue(_ session: [String: Any]?) -> TimeInterval? {
        (session?["CGSSessionScreenLockedTime"] as? NSNumber)?.doubleValue
    }

    /// The lock screen is there, on every display. It may still fade in.
    static var isDrawn: Bool {
        var displays = [CGDirectDisplayID](repeating: 0, count: 32), n: UInt32 = 0
        guard CGGetActiveDisplayList(32, &displays, &n) == .success,
              let windows = CGWindowListCopyWindowInfo(.optionOnScreenOnly, kCGNullWindowID) as? [[String: Any]] else { return false }
        return isDrawn(displays.prefix(Int(n)).map(CGDisplayBounds), windows: windows)
    }

    /// `windows`: what the window list says about those on the screens. On macOS 27.3, loginwindow has one per
    /// display and one behind them that covers all. That one is there as soon as the Mac is locked, but clear until
    /// the others came (0.1 seconds after the first of them, and 0.7 after "locked", in a virtual Mac).
    static func isDrawn(_ displays: [CGRect], windows: [[String: Any]]) -> Bool {
        var covered = Set<Int>()
        for w in windows where w[kCGWindowOwnerName as String] as? String == "loginwindow" {
            guard let b = w[kCGWindowBounds as String] as? NSDictionary, let frame = CGRect(dictionaryRepresentation: b) else { continue }
            let over = displays.indices.filter { frame.contains(displays[$0]) }
            if !over.isEmpty, w[kCGWindowAlpha as String] as? Double ?? 0 < 1 { return false }
            covered.formUnion(over)
        }
        return !displays.isEmpty && covered.count == displays.count
    }

    /// The stream shows the lock screen, and input reaches it. nil also while this user isn't the one at the screen.
    static func shows(_ session: [String: Any]?) -> HostScreenState? {
        guard let session, session[kCGSessionOnConsoleKey as String] as? Bool == true else { return nil }
        return isLocked(session) ? HostScreenState(screen: .lock, access: [.shown, .input]) : .desktop
    }
}
