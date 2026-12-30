import Foundation
import GlideCore

/// When a picture of the other computer's screen may be kept (`KeptPictures`): never one of a lock or sign-in screen, or
/// of a question that the system protects. Only the other computer knows what it shows, and it notices a change a
/// moment late. So a picture is kept only if
/// - the computer has said in this connection that it shows its desktop, and is sure of it (PROTOCOL.md §3.7),
/// - the picture came after that, and
/// - the computer has then answered a ping that left here `wait` seconds after the picture was taken, and hasn't said
///   anything else before that answer.
///
/// A question for an administrator that is an ordinary window there can't be told from other windows.
public struct PictureRule: Sendable {
    public enum Step: Equatable, Sendable {
        /// Hold on to the picture that is shown now. It isn't good yet.
        case take
        /// The one that was taken is good. It replaces the one before.
        case keep
        /// The one that was taken is not.
        case drop
    }

    /// How old the kept picture may get.
    public static let every: TimeInterval = 5
    public static let wait: TimeInterval = 2

    /// Pictures from this time on show the desktop. nil: the computer didn't say so, or isn't sure.
    private var from: TimeInterval?
    /// It has said something in this connection.
    private var hasSpoken = false
    /// A picture came since `from`.
    private var isNew = false
    /// When the one that isn't good yet was taken.
    private var taken: TimeInterval?
    private var last = -TimeInterval.infinity

    /// For a new connection.
    public init() {}

    public mutating func said(_ s: HostScreenState, at now: TimeInterval) -> Step? {
        defer { hasSpoken = true }
        guard s.screen == .desktop, s.access.contains(.shown), !s.access.contains(.unsure) else {
            from = nil
            isNew = false
            return drop()
        }
        // After a lock screen, a picture of it may still be on its way, or fading there.
        if from == nil { from = hasSpoken ? now + Self.wait : now }
        return nil
    }

    /// A picture reached the screen. Use the time it arrived, before decoding and any wait for display.
    public mutating func shown(at now: TimeInterval) { if let from, now >= from { isNew = true } }

    public mutating func tick(at now: TimeInterval) -> Step? {
        guard isNew, taken == nil, now - last >= Self.every else { return nil }
        (taken, last) = (now, now)
        return .take
    }

    /// The computer answered a ping that was sent at `sent`.
    public mutating func answered(pingOf sent: TimeInterval) -> Step? {
        guard let t = taken, sent >= t + Self.wait else { return nil }
        taken = nil
        return .keep
    }

    /// The connection is over.
    public mutating func ended() -> Step? {
        let step = drop()
        self = PictureRule()
        return step
    }

    private mutating func drop() -> Step? {
        guard taken != nil else { return nil }
        taken = nil
        // The next one as soon as there is a good one.
        last = -.infinity
        return .drop
    }
}
