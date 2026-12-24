import CoreGraphics
import Foundation

/// Whether this Mac is locked, or another user is at its screen (fast user switching).
enum ScreenLock {
    static var isLocked: Bool { isLocked(CGSessionCopyCurrentDictionary() as? [String: Any]) }

    /// `session`: what macOS says about this user's session. Without an answer it counts as not
    /// locked, as on the Windows host. The lock key isn't documented; macOS leaves it out while unlocked.
    static func isLocked(_ session: [String: Any]?) -> Bool {
        guard let session else { return false }
        return session["CGSSessionScreenIsLocked"] as? Bool == true || session[kCGSessionOnConsoleKey as String] as? Bool == false
    }
}
