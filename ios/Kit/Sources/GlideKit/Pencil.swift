import CoreGraphics
import Foundation
import GlideCore

/// The Apple Pencil at one moment, as iOS says it, and what that is for the other computer (PROTOCOL.md §3.10).
public struct Pencil: Equatable, Sendable {
    /// In the view.
    public var point: CGPoint
    /// `UITouch.force` and `maximumPossibleForce`.
    public var force: CGFloat, maxForce: CGFloat
    /// Radians from the glass: 0 lies flat, a quarter turn stands upright.
    public var altitude: CGFloat
    /// The direction in the view, y down, in which the upper end leans, as a unit vector. Zero where iOS can't tell.
    public var lean: CGPoint
    /// Radians clockwise around its own axis. 0 is also what a Pencil without it says.
    public var roll: CGFloat

    public init(point: CGPoint, force: CGFloat = 0, maxForce: CGFloat = 0, altitude: CGFloat = .pi / 2, lean: CGPoint = .zero, roll: CGFloat = 0) {
        (self.point, self.force, self.maxForce, self.altitude, self.lean, self.roll) = (point, force, maxForce, altitude, lean, roll)
    }

    /// `n`: where `point` is in the picture, 0...1.
    public func state(at n: CGPoint, touches: Bool) -> PenState {
        PenState(flags: touches ? [.inRange, .touches] : .inRange, x: Float(n.x), y: Float(n.y), pressure: touches ? pressure : 0,
                 tiltX: tilt(lean.x), tiltY: tilt(lean.y), rotation: rotation)
    }

    /// Never 0 while it touches: iOS begins a line with that, before it has measured anything.
    private var pressure: UInt16 { maxForce > 0 ? max(PadState.part(Float(force / maxForce)), 1) : .max }

    /// How far it leans along one axis, seen from the side: degrees from upright. The view's x goes to the right and
    /// its y towards the user, as the protocol's.
    private func tilt(_ along: CGFloat) -> Int8 {
        // The cosine of a quarter turn isn't quite 0, and lying flat that would count as all of it.
        guard along.isFinite, altitude.isFinite, abs(along) > 1e-6 else { return 0 }
        let flat = min(max(altitude, 0), .pi / 2)
        return Int8((atan2(along * cos(flat), sin(flat)) * 180 / .pi).rounded())
    }

    private var rotation: UInt16 {
        guard roll.isFinite, roll != 0 else { return PenState.noRotation }
        let d = (roll * 180 / .pi).rounded().truncatingRemainder(dividingBy: 360)
        return UInt16(d < 0 ? d + 360 : d)
    }
}
