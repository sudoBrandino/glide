import CoreGraphics
import Foundation
import GlideCore

/// The picture size to ask for (docs/design/IOS.md "Picture"). The initial request is landscape.
/// A Mac can then fit its desktop to a specific iPad window.
public struct PictureSize: Equatable, Sendable {
    /// The device's screen, or the monitor connected to it, in pixels.
    public private(set) var screen: (w: Int, h: Int)
    private let resolution: StreamResolution
    /// What the display that is shown has. 0 = not known.
    private var display = 0
    private var zoom: CGFloat = 1
    /// How much of `screen` is asked for: 0 = the start size, else a step of `steps`.
    private var step = 0
    private var lowerSince: TimeInterval?

    static let steps: [CGFloat] = [1, 1.5, 2, 3, 4]
    static let maxWidth = 3840
    static let lowerAfter = 10.0

    public init(pixels: CGSize, resolution: StreamResolution = .display) {
        screen = Self.landscape(pixels)
        self.resolution = resolution
    }

    private static func landscape(_ s: CGSize) -> (w: Int, h: Int) {
        let w = Int(max(s.width, s.height).rounded()), h = Int(min(s.width, s.height).rounded())
        return w > 0 && h > 0 ? (w, h) : (1920, 1080)
    }

    /// The usable window in points, as turned. The Mac supplies 2× backing on its
    /// virtual display. Preserve the shape even in Split View, or fall back to fit
    /// when there's no usable desktop of that shape inside the host's limits.
    public static func matchWindow(_ points: CGSize) -> DisplayMatch.Size? {
        let w = points.width, h = points.height
        guard w.isFinite, h.isFinite, w >= 300, h >= 300 else { return nil }
        let lower = max(640 / w, 480 / h), upper = min(1920 / w, 1728 / h)
        guard lower <= upper else { return nil }
        let scale = min(max(lower, 1), upper)
        return DisplayMatch.Size(width: Int((w * scale).rounded()), height: Int((h * scale).rounded()))
    }

    public mutating func setScreen(_ pixels: CGSize) { screen = Self.landscape(pixels) }

    /// The size for the next connection: readable text on a display made for this device.
    public static func start(_ screen: (w: Int, h: Int), resolution: StreamResolution = .display) -> (w: Int, h: Int) {
        resolution.request(w: screen.w * 2 / 3, h: screen.h * 2 / 3)
    }

    public var request: (w: Int, h: Int) {
        let start = Self.start(screen, resolution: resolution)
        guard step > 0 else { return start }
        let k = Self.steps[step - 1]
        let most = max(min(Self.maxWidth, display), start.w)
        let w = min(Double(screen.w) * k, Double(most))
        return resolution.request(w: Int(w), h: Int(w * Double(screen.h) / Double(screen.w)))
    }

    public mutating func reset() { display = 0; step = 0; lowerSince = nil }

    /// `pixelWidth` of the display that is shown (`DisplayList`).
    public mutating func setDisplay(pixelWidth: Int, now: TimeInterval) { display = pixelWidth; follow(now) }
    public mutating func setZoom(_ z: CGFloat, now: TimeInterval) { zoom = z; follow(now) }

    /// When the size goes down again by itself.
    public var deadline: TimeInterval? { lowerSince.map { $0 + Self.lowerAfter } }
    public mutating func tick(_ now: TimeInterval) { follow(now) }

    private mutating func follow(_ now: TimeInterval) {
        // A display that isn't larger than the start size is one the host made for this viewer.
        guard display > Self.start(screen, resolution: resolution).w else { step = 0; lowerSince = nil; return }
        let wanted = (Self.steps.firstIndex { $0 >= zoom - 0.05 } ?? Self.steps.count - 1) + 1
        if wanted >= step {
            step = wanted
            lowerSince = nil
        } else if let since = lowerSince {
            if now - since >= Self.lowerAfter { step = wanted; lowerSince = nil }
        } else { lowerSince = now }
    }

    public static func == (a: PictureSize, b: PictureSize) -> Bool {
        a.screen == b.screen && a.resolution == b.resolution && a.display == b.display && a.zoom == b.zoom && a.step == b.step && a.lowerSince == b.lowerSince
    }
}
