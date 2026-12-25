import CoreGraphics
import Foundation

// The connection bar of a full-screen session: when it shows and when it hides. The same rules as
// the Windows viewer's (windows/src/connbar.rs). Pure state; the view is
// Sources/glide-host/Viewer/ConnectionBarView.swift.
//
// - Shown when the pointer touches the top edge in the middle third of the window, so reaching for
//   something in the PC's top corners doesn't bring it up. Not during a drag.
// - Stays while the pointer is on it (or just beside it) or its menu is open; hides `hideAfter`
//   once the pointer has left. Pinned: always shown.
// - While this Mac's microphone is on for the other computer (`kept`), a small bar with only that sign
//   stays when the rest goes; the pointer on it brings the whole bar back.

public struct ConnectionBar: Equatable, Sendable {
    public static let revealHeight: CGFloat = 4
    public static let hideAfter: TimeInterval = 1.5
    static let margin: CGFloat = 6

    public var pinned = false
    /// This Mac's microphone is on for the other computer: its sign has to stay in view.
    public var kept = false
    private var shown = false
    /// Its menu is open.
    private var held = false
    private var hideAt: TimeInterval?

    public init(pinned: Bool = false) { self.pinned = pinned }

    public var visible: Bool { !small || kept }

    /// Only the sign is there, not the whole bar. The pointer on it brings the bar.
    public var small: Bool { !(pinned || shown || held) }

    /// The timer only needs to run while something can still change.
    public var needsTimer: Bool { hideAt != nil }

    /// Where touching the top edge shows the bar, in a view `width` wide (y down). `top`: the
    /// safe area's inset (a notch), which the pointer also counts as the edge.
    public static func revealZone(width: CGFloat, top: CGFloat = 0) -> CGRect {
        CGRect(x: width / 3, y: 0, width: width / 3, height: max(top, 0) + revealHeight)
    }

    /// The pointer moved to `p` (nil: outside the window). `bar`: the bar's frame, shown or not.
    /// Returns true if it appeared or went away.
    @discardableResult
    public mutating func pointer(_ p: CGPoint?, width: CGFloat, top: CGFloat = 0, bar: CGRect, dragging: Bool = false, now: TimeInterval) -> Bool {
        let before = visible
        let near = p.map { visible && bar.insetBy(dx: -Self.margin, dy: -Self.margin).contains($0) } ?? false
        let atEdge = !dragging && (p.map { Self.revealZone(width: width, top: top).contains($0) } ?? false)
        if near || atEdge {
            shown = true
            hideAt = nil
        } else if shown, hideAt == nil {
            hideAt = now + Self.hideAfter
        }
        return before != visible
    }

    /// The pointer is on the visible bar: its input stays here.
    public func hit(_ p: CGPoint, bar: CGRect) -> Bool { visible && bar.contains(p) }

    @discardableResult
    public mutating func tick(now: TimeInterval) -> Bool {
        let before = visible
        if !held, let t = hideAt, now >= t {
            shown = false
            hideAt = nil
        }
        return before != visible
    }

    /// Show it for `seconds` (entering full screen), unless the pointer comes to it.
    @discardableResult
    public mutating func reveal(for seconds: TimeInterval = ConnectionBar.hideAfter, now: TimeInterval) -> Bool {
        let before = visible
        shown = true
        hideAt = now + seconds
        return before != visible
    }

    public mutating func hold() { held = true }

    public mutating func release(now: TimeInterval) {
        held = false
        if shown { hideAt = now + Self.hideAfter }
    }

    /// Full screen ended: gone at once (pinning is kept for the next time).
    public mutating func reset() {
        shown = false
        held = false
        hideAt = nil
    }
}
