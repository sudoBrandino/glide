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

    private static var session: [String: Any]? { CGSessionCopyCurrentDictionary() as? [String: Any] }

    /// `session`: what macOS says about this user's session. Without an answer it counts as locked, as
    /// for files on the other hosts: only they ask. The lock key isn't documented; macOS leaves it out
    /// while unlocked.
    ///
    /// Two public reports (openai/codex issue 58545, hejingzhouai/geminidock pull request 19; macOS 27)
    /// say that macOS sets it as soon as a screen saver starts, not only after the delay from the
    /// settings, and even if no password is asked for. Then a Mac counts as locked too early rather
    /// than too late. Not documented, and not tried by us.
    static func isLocked(_ session: [String: Any]?) -> Bool {
        guard let session else { return true }
        return session["CGSSessionScreenIsLocked"] as? Bool == true || session[kCGSessionOnConsoleKey as String] as? Bool == false
    }

    /// The stream shows the lock screen, and input reaches it. nil also while this user isn't the one at the screen.
    static func shows(_ session: [String: Any]?) -> HostScreenState? {
        guard let session, session[kCGSessionOnConsoleKey as String] as? Bool == true else { return nil }
        return isLocked(session) ? HostScreenState(screen: .lock, access: [.shown, .input]) : .desktop
    }
}
