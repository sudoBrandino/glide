import Foundation

/// How long a button is held. SwiftUI's buttons act on release after any time; only a menu that opens stops them. When
/// the app is too busy to open it, a long press would count as a tap.
public struct PressLength: Equatable, Sendable {
    /// Longer than iOS waits before it opens a menu.
    public static let tap: TimeInterval = 1
    private var began: TimeInterval?, ended: TimeInterval?
    public init() {}

    public mutating func press(_ down: Bool, at now: TimeInterval) {
        if down { began = now; ended = nil } else { ended = now }
    }

    /// The press is over, whatever came of it.
    public mutating func forget() { if ended != nil { self = PressLength() } }

    /// Without a press it is VoiceOver, a keyboard or a voice: that always counts.
    public func isTap(at now: TimeInterval) -> Bool { began.map { (ended ?? now) - $0 < Self.tap } ?? true }
}
