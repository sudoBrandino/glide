import CoreGraphics
import Foundation

// What the Mac viewer asks the other computer to stream: the picture size (`ViewSize`) and the
// frame rate (`SetMode` max_fps), PROTOCOL.md §3. By default both follow this Mac's display; the
// limits exist for a slow connection. Same names, sizes and rounding as the Windows viewer's
// "Stream resolution" (windows/src/view_size.rs).

/// Session menu / Settings "Stream resolution" (viewer.json `streamResolution`).
public enum StreamResolution: String, CaseIterable, Codable, Sendable {
    /// This Mac's display, in physical pixels.
    case display
    case max2560 = "2560"
    case max1920 = "1920"

    public static let minimum = (w: 640, h: 360)
    public static let maximum = (w: 7680, h: 4320)

    public var title: String {
        switch self {
        case .display: return "Match This Mac's Display"
        case .max2560: return "Up to 2560 Wide"
        case .max1920: return "Up to 1920 Wide"
        }
    }

    public var maxWidth: Int? {
        switch self {
        case .display: return nil
        case .max2560: return 2560
        case .max1920: return 1920
        }
    }

    /// The screen a host that isn't a Mac can fit its own to (PROTOCOL.md §3.3): this Mac's display,
    /// `w` x `h` physical pixels, limited like the picture. Things on it then still come out as large
    /// as on this Mac.
    public func screen(w: Int, h: Int, scale: Double) -> ViewerScreen {
        let f = min(Double(maxWidth ?? StreamResolution.maximum.w) / Double(max(w, 1)), 1)
        func u16(_ v: Double) -> UInt16 { UInt16(clamping: Int((v * f).rounded())) }
        return ViewerScreen(w: u16(Double(w)), h: u16(Double(h)), scale: u16(scale * 100))
    }

    /// The size to ask for on a display of `w` x `h` physical pixels: scaled down (shape kept) to
    /// this limit and to `maximum`, up to at least `minimum`, in even numbers.
    public func request(w: Int, h: Int) -> (w: Int, h: Int) {
        guard w > 0, h > 0 else { return (1920, 1080) }
        let wf = Double(w), hf = Double(h)
        let (minW, minH) = StreamResolution.minimum
        let capW = min(max(maxWidth ?? StreamResolution.maximum.w, minW), StreamResolution.maximum.w)
        var scale = min(Double(capW) / wf, Double(StreamResolution.maximum.h) / hf, 1)
        if wf * scale < Double(minW) || hf * scale < Double(minH) { scale = max(Double(minW) / wf, Double(minH) / hf) }
        func fit(_ v: Double, _ lo: Int, _ hi: Int) -> Int { min(max(Int(min(v.rounded(), 1e6)), lo), hi) & ~1 }
        return (fit(wf * scale, minW, capW), fit(hf * scale, minH, StreamResolution.maximum.h))
    }
}

/// Session menu / Settings "Frame rate" (viewer.json `maxFrameRate`: 0 = this Mac's display).
public enum FrameRateLimit: Int, CaseIterable, Codable, Sendable {
    case display = 0
    case fps60 = 60
    case fps30 = 30

    public var title: String {
        switch self {
        case .display: return "Match This Mac's Display"
        case .fps60: return "Up to 60 fps"
        case .fps30: return "Up to 30 fps"
        }
    }

    /// The rate to ask for on a display refreshing at `screen` Hz (never faster than it can show).
    public func request(screen: Int) -> Int {
        let hz = screen > 0 ? screen : 60
        return self == .display ? min(hz, 255) : min(hz, rawValue)
    }
}

/// When the session window follows a new stream size.
public enum SessionWindowSizing {
    /// True for the first picture and when its shape changes (another display, a rotated one).
    /// A new size of the same shape (a resolution limit) keeps the window as the person left it.
    public static func shouldResize(from old: CGSize?, to new: CGSize) -> Bool {
        guard new.width > 0, new.height > 0 else { return false }
        guard let old, old.width > 0, old.height > 0 else { return true }
        let a = old.width / old.height, b = new.width / new.height
        return abs(a - b) / a > 0.01
    }

    /// The status card fits in this with its text, the countdown and both buttons (points).
    public static let smallest = CGSize(width: 460, height: 260)

    /// The window's content for a picture of `picture` pixels, in points: one pixel of it on one of the screen's, in its
    /// shape. A very small one is enlarged, so that the card can be read, and none is larger than `room`.
    public static func content(for picture: CGSize, scale: CGFloat, room: CGSize?) -> CGSize {
        guard picture.width > 0, picture.height > 0, scale > 0 else { return smallest }
        let w = picture.width / scale, h = picture.height / scale
        var times = max(1, smallest.width / w, smallest.height / h)
        if let room, room.width > 0, room.height > 0 { times = min(times, room.width / w, room.height / h) }
        return CGSize(width: w * times, height: h * times)
    }
}
