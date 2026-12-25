import CoreGraphics

/// The handle of a session's bar: at the left or right edge, at any height. Points of the free part of the screen.
public struct EdgeHandle: Equatable, Sendable {
    public var isRight: Bool
    /// 0...1 of the height.
    public var y: CGFloat

    public init(isRight: Bool, y: CGFloat) { self.isRight = isRight; self.y = min(max(y.isFinite ? y : 0.5, 0), 1) }

    /// What takes touches. What is drawn is much thinner.
    public static let touch = CGSize(width: 44, height: 88)
    /// How far a finger goes until it is clear what it does.
    static let slop: CGFloat = 8

    /// The middle of something this large at the handle's place, inside `room`.
    public func center(_ size: CGSize, in room: CGSize) -> CGPoint {
        func inside(_ v: CGFloat, _ half: CGFloat, _ all: CGFloat) -> CGFloat { all <= 2 * half ? all / 2 : min(max(v, half), all - half) }
        return CGPoint(x: isRight ? room.width - size.width / 2 : size.width / 2, y: inside(y * room.height, size.height / 2, room.height))
    }

    public enum Drag: Equatable, Sendable {
        /// Toward the middle: opens the bar.
        case pull
        /// Along the edge, or away with it to the other side.
        case move
    }

    /// nil: not clear yet.
    public func drag(dx: CGFloat, dy: CGFloat) -> Drag? {
        guard hypot(dx, dy) >= Self.slop else { return nil }
        let inward = isRight ? -dx : dx
        return inward > abs(dy) ? .pull : .move
    }

    /// Let go at `p`: it keeps to the nearer side.
    public mutating func drop(at p: CGPoint, in room: CGSize) {
        guard room.width > 0, room.height > 0 else { return }
        self = EdgeHandle(isRight: p.x > room.width / 2, y: p.y / room.height)
    }
}
