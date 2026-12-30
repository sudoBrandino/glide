import CoreGraphics
import Foundation
import GlideCore

/// Where the other computer's picture is on this screen: fitted, zoomed in, moved. View points, y down.
public struct Viewport: Equatable, Sendable {
    /// The picture's size in its own pixels.
    public private(set) var content = CGSize(width: 1920, height: 1080)
    /// The part of the view that is free: not under the keyboard, not under the notch.
    public private(set) var bounds = CGRect.zero
    /// The same without the keyboard. The picture's size depends on this one: a keyboard doesn't make it smaller.
    public private(set) var whole = CGRect.zero
    /// 1 = the whole picture fits.
    public private(set) var zoom: CGFloat = 1
    /// The point of the picture (0...1) in the middle of `bounds`.
    private var center = CGPoint(x: 0.5, y: 0.5)
    /// The zoom is still the one it starts with: nobody chose another since the device was turned.
    public private(set) var isStart = true

    /// Only an iPad window offers Fill height. A connected monitor always shows the whole desktop.
    public private(set) var fillHeight: Bool?

    /// A whole-desktop choice takes priority over automatic zoom, including in a narrow window.
    public private(set) var fitsDesktop = false

    public mutating func fitDesktop(_ on: Bool) {
        fitsDesktop = on
        isStart = true
        center = CGPoint(x: 0.5, y: 0.5)
        restart()
        settle()
    }

    public init(fillHeight: Bool? = nil) { self.fillHeight = fillHeight }

    private var fit: CGRect { PointerMath.fitRect(content: content, in: whole) }

    /// Keep the menu bar and Dock visible. Don't start with a narrow slice of an ultrawide display.
    public var canFillHeight: Bool {
        !fitsDesktop && fillHeight != nil && whole.width > whole.height && whole.height > 0 &&
            fit.height < whole.height - 1 && fillZoom <= 1.5
    }

    /// On an upright iPhone the picture fills the height with at least three tenths of its width in sight.
    public var startZoom: CGFloat {
        if fitsDesktop { return 1 }
        if canFillHeight, fillHeight == true { return fillZoom }
        let f = fit
        guard whole.width < 600, f.width > 0, f.height > 0, f.height * 2 < whole.height else { return 1 }
        return min(fillZoom, whole.width / f.width / 0.3, maxZoom)
    }

    /// Some of the picture is outside.
    public var overflows: Bool { rect.width > bounds.width + 1 || rect.height > bounds.height + 1 }

    public var isZoomed: Bool { zoom > 1.001 }

    /// Up to where a pixel of the picture is three points wide, and at least four times.
    public var maxZoom: CGFloat {
        let fit = self.fit
        guard fit.width > 0 else { return 4 }
        return min(max(4, 3 * content.width / fit.width), 16)
    }

    /// The picture on the screen.
    public var rect: CGRect {
        let fit = self.fit
        let w = fit.width * zoom, h = fit.height * zoom
        return CGRect(x: bounds.midX - center.x * w, y: bounds.midY - center.y * h, width: w, height: h)
    }

    public mutating func setContent(_ size: CGSize) {
        guard size.width > 0, size.height > 0 else { return }
        content = size
        restart()
        settle()
    }

    /// `b`: what is free now. `whole`: what is free without the keyboard.
    public mutating func setBounds(_ b: CGRect, whole w: CGRect? = nil) {
        let w = w ?? b
        guard b.width > 0, b.height > 0, w.width > 0, w.height > 0 else { return }
        // Turned: it starts again.
        if (w.height > w.width) != (whole.height > whole.width) { isStart = true }
        (bounds, whole) = (b, w)
        restart()
        settle()
    }

    private mutating func restart() { if isStart { zoom = startZoom } }

    /// `p` (0...1) comes to the middle, as far as the picture's edges allow.
    public mutating func show(_ p: CGPoint) {
        center = p
        settle()
    }

    /// `anchor` stays over the same point of the picture.
    public mutating func zoom(by factor: CGFloat, at anchor: CGPoint) {
        guard factor.isFinite, factor > 0 else { return }
        setZoom(zoom * factor, at: anchor)
    }

    public mutating func setZoom(_ z: CGFloat, at anchor: CGPoint) {
        let p = unclamped(anchor)
        isStart = false
        zoom = min(max(z, 1), maxZoom)
        let r = rect
        guard r.width > 0, r.height > 0 else { return }
        // center so that p lands on the anchor again.
        center = CGPoint(x: p.x - (anchor.x - bounds.midX) / r.width, y: p.y - (anchor.y - bounds.midY) / r.height)
        settle()
    }

    /// Double tap with two fingers, the zoom button: in to a readable size, or back to the whole picture.
    public mutating func toggleZoom(at anchor: CGPoint) {
        if canFillHeight {
            fillHeight = !isZoomed
            setZoom(startZoom, at: anchor)
            // Follow the window through resizing and changes in the encoded picture's size.
            isStart = true
            return
        }
        setZoom(isZoomed ? 1 : startZoom > 1 ? startZoom : min(max(2.5, fillZoom), maxZoom), at: anchor)
    }

    /// The zoom at which the picture covers `whole`.
    public var fillZoom: CGFloat {
        let fit = self.fit
        guard fit.width > 0, fit.height > 0 else { return 1 }
        return max(whole.width / fit.width, whole.height / fit.height)
    }

    /// Moves the picture with the fingers. Returns whether it moved.
    @discardableResult
    public mutating func pan(dx: CGFloat, dy: CGFloat) -> Bool {
        let r = rect, before = center
        guard r.width > 0, r.height > 0 else { return false }
        center.x -= dx / r.width
        center.y -= dy / r.height
        settle()
        return abs(center.x - before.x) > 1e-9 || abs(center.y - before.y) > 1e-9
    }

    /// Moves the picture just enough that `p` (0...1) is inside, away from the edge.
    public mutating func reveal(_ p: CGPoint) {
        let at = point(p)
        let mx = min(96, bounds.width / 4), my = min(96, bounds.height / 4)
        let inner = bounds.insetBy(dx: mx, dy: my)
        let dx = at.x < inner.minX ? inner.minX - at.x : at.x > inner.maxX ? inner.maxX - at.x : 0
        let dy = at.y < inner.minY ? inner.minY - at.y : at.y > inner.maxY ? inner.maxY - at.y : 0
        if dx != 0 || dy != 0 { pan(dx: dx, dy: dy) }
    }

    /// A point on the screen as a point of the picture, 0...1 (at its edge when it's beside it).
    public func normalized(_ p: CGPoint) -> CGPoint {
        let n = unclamped(p)
        return CGPoint(x: min(max(n.x, 0), 1), y: min(max(n.y, 0), 1))
    }

    /// A point of the picture on the screen.
    public func point(_ n: CGPoint) -> CGPoint {
        let r = rect
        return CGPoint(x: r.minX + n.x * r.width, y: r.minY + n.y * r.height)
    }

    /// The same, outside of 0...1 where it is beside the picture.
    func unclamped(_ p: CGPoint) -> CGPoint {
        let r = rect
        guard r.width > 0, r.height > 0 else { return CGPoint(x: 0.5, y: 0.5) }
        return CGPoint(x: (p.x - r.minX) / r.width, y: (p.y - r.minY) / r.height)
    }

    /// No gap beside the picture where it is larger than `bounds`, centered where it is smaller.
    private mutating func settle() {
        zoom = min(max(zoom, 1), maxZoom)
        let fit = self.fit
        func axis(_ c: CGFloat, _ size: CGFloat, _ room: CGFloat) -> CGFloat {
            guard size > room, size > 0 else { return 0.5 }
            let half = room / size / 2
            return min(max(c, half), 1 - half)
        }
        center = CGPoint(x: axis(center.x, fit.width * zoom, bounds.width), y: axis(center.y, fit.height * zoom, bounds.height))
    }
}

/// The pointer on the other computer in trackpad mode: moved by the finger, faster when the finger is.
public struct RemotePointer: Equatable, Sendable {
    /// 0...1 of the picture.
    public private(set) var position = CGPoint(x: 0.5, y: 0.5)

    public init() {}

    public mutating func set(_ p: CGPoint) { position = CGPoint(x: min(max(p.x, 0), 1), y: min(max(p.y, 0), 1)) }

    /// `rect`: the picture on the screen. A slow finger moves the pointer as far as itself, a fast one up to three times.
    public mutating func move(dx: CGFloat, dy: CGFloat, seconds: TimeInterval, in rect: CGRect) {
        guard rect.width > 0, rect.height > 0 else { return }
        let gain = Self.gain(speed: hypot(dx, dy) / CGFloat(max(seconds, 0.001)))
        set(CGPoint(x: position.x + dx * gain / rect.width, y: position.y + dy * gain / rect.height))
    }

    /// `speed` in points per second.
    public static func gain(speed: CGFloat) -> CGFloat {
        let slow: CGFloat = 60, fast: CGFloat = 1100
        let t = min(max((speed - slow) / (fast - slow), 0), 1)
        return 1 + 2 * t * t * (3 - 2 * t)
    }
}
