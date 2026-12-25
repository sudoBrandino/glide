import Foundation

/// What the viewer shows in hybrid mode (PROTOCOL.md §3.1): 4:2:0 pictures of the base layer, 4:4:4
/// pictures of the sharp layer, and base pictures of which only some rectangles changed.
///
/// Two decoders work side by side, so their pictures can come out in another order than the frames
/// went in. The result is always the one of applying the frames in arrival order, but nothing waits:
///
/// - A base picture shows the whole screen, only softer. While no sharp pixels are shown, every base
///   picture is shown as it is, rectangles or not: exactly what fast mode does.
/// - Rectangles of a base picture are put on top of the sharp one, which stays everywhere else.
/// - Changes that overtook a sharp picture are shown at once, and go on top of it when it comes.
/// - A sharp picture that a later whole base picture has overtaken is dropped.
///
/// `Picture` is a decoded picture (a CVPixelBuffer). Not thread safe.
public struct CanvasOrder<Picture> {
    public enum Step {
        /// The picture on screen stays.
        case none
        /// Show this picture as it is.
        case show(Picture)
        /// Copy `rects` of `from` onto what is shown now.
        case patch(from: Picture, rects: [FrameRect])
        /// Show `on` with `rects` of `from` on top.
        case merge(on: Picture, from: Picture, rects: [FrameRect])
    }

    /// Past this many the changes waiting for a sharp picture are kept as one rectangle around them.
    static var maxWaiting: Int { FrameRect.maxPerFrame }

    private var next = 0
    /// Frames before this one belong to an earlier stream.
    private var first = 0
    /// Sharp frames being decoded, oldest first.
    private var pending: [Int] = []
    /// The last whole base frame that came in, and the last that was shown.
    private var fullArrived = -1, fullShown = -1
    private var sharpShown = -1
    /// The newest decoded base picture. Its rectangles hold what every earlier one's did.
    private var base: Picture?
    /// Changes behind the oldest pending sharp frame.
    private var waiting: [(seq: Int, rect: FrameRect)] = []

    public init() {}

    /// Sharp pixels are on screen.
    public var showsSharp: Bool { sharpShown > fullShown }

    /// A new stream begins: what is still being decoded no longer counts.
    public mutating func reset() {
        first = next
        pending = []
        waiting = []
        base = nil
        (fullArrived, fullShown, sharpShown) = (next - 1, next - 1, next - 1)
    }

    /// A frame came in. Its number goes to `decoded…` or `failed`.
    public mutating func arrived(sharp: Bool, rects: [FrameRect]?) -> Int {
        defer { next += 1 }
        if sharp { pending.append(next) } else if rects == nil { fullArrived = next }
        return next
    }

    /// Whether sharp frame `seq` still has to be decoded: no later frame replaces all of it.
    public func isWanted(_ seq: Int) -> Bool { seq > fullArrived && pending.last == seq }

    /// Sharp frame `seq` wasn't decoded.
    public mutating func failed(sharp seq: Int) { settle(seq) }

    /// Base frame `seq` is decoded; frames of one layer come in order. `rects`: nil = all of it changed.
    public mutating func decoded(base picture: Picture, _ seq: Int, rects: [FrameRect]?) -> Step {
        guard seq >= first else { return .none }
        base = picture
        guard let rects else {
            waiting.removeAll { $0.seq < seq }
            fullShown = seq
            return showsSharp ? .none : .show(picture)
        }
        if let oldest = pending.first, oldest < seq { wait(for: rects, seq) }
        guard !rects.isEmpty, seq > sharpShown else { return .none }
        return showsSharp ? .patch(from: picture, rects: rects) : .show(picture)
    }

    /// Sharp frame `seq` is decoded.
    public mutating func decoded(sharp picture: Picture, _ seq: Int) -> Step {
        let later = waiting.filter { $0.seq > seq }.map(\.rect)
        settle(seq)
        guard seq > fullShown, seq > sharpShown else { return .none }
        sharpShown = seq
        guard let base, !later.isEmpty else { return .show(picture) }
        return .merge(on: picture, from: base, rects: later)
    }

    /// The sharp pixels are lost (the canvas couldn't be made): the base picture to show instead.
    public mutating func dropSharp() -> Picture? {
        sharpShown = -1
        return base
    }

    private mutating func settle(_ seq: Int) {
        pending.removeAll { $0 == seq }
        if let oldest = pending.first { waiting.removeAll { $0.seq < oldest } } else { waiting = [] }
    }

    private mutating func wait(for rects: [FrameRect], _ seq: Int) {
        for r in rects.count > Self.maxWaiting ? [FrameRect.around(rects)] : rects {
            waiting.removeAll { r.contains($0.rect) }
            waiting.append((seq, r))
        }
        if waiting.count > Self.maxWaiting { waiting = [(seq, FrameRect.around(waiting.map(\.rect)))] }
    }
}

extension FrameRect {
    var maxX: Int { Int(x) + Int(w) }
    var maxY: Int { Int(y) + Int(h) }

    func contains(_ o: FrameRect) -> Bool { o.x >= x && o.y >= y && o.maxX <= maxX && o.maxY <= maxY }

    /// The smallest rectangle around `rects`.
    static func around(_ rects: [FrameRect]) -> FrameRect {
        guard let x = rects.map(\.x).min(), let y = rects.map(\.y).min(), let r = rects.map(\.maxX).max(), let b = rects.map(\.maxY).max() else {
            return FrameRect(x: 0, y: 0, w: 0, h: 0)
        }
        return FrameRect(x: x, y: y, w: UInt16(clamping: r - Int(x)), h: UInt16(clamping: b - Int(y)))
    }

    /// More than any Glide host sends for one frame (they send a whole picture then).
    public static let maxPerFrame = 512

    /// A frame's rectangles, cut to the picture. Copying them never costs more than the whole picture,
    /// whatever the host sent: too many, or too much on top of each other, become one around them all.
    public static func limited(_ rects: [FrameRect], width: Int, height: Int) -> [FrameRect] {
        let inside = rects.compactMap { $0.clamped(width: width, height: height) }
        let area = inside.reduce(0) { $0 + Int($1.w) * Int($1.h) }
        return inside.count > maxPerFrame || area > width * height ? [around(inside)] : inside
    }

    /// The part inside a `width`×`height` picture; nil if none is.
    public func clamped(width: Int, height: Int) -> FrameRect? {
        let r = min(maxX, width), b = min(maxY, height)
        guard Int(x) < r, Int(y) < b else { return nil }
        return FrameRect(x: x, y: y, w: UInt16(clamping: r - Int(x)), h: UInt16(clamping: b - Int(y)))
    }
}

/// Puts parts of a 4:2:0 picture onto a 4:4:4 one with the processor (8 bits, color interleaved): for a
/// few letters that takes less time than waking the graphics card. The viewer's shader does the same
/// arithmetic.
public enum SoftPatch {
    /// The two planes of a picture: brightness, and Cb and Cr side by side.
    public struct Planes {
        var luma: UnsafeMutablePointer<UInt8>, lumaStride: Int
        var chroma: UnsafeMutablePointer<UInt8>, chromaStride: Int
        public init(luma: UnsafeMutablePointer<UInt8>, lumaStride: Int, chroma: UnsafeMutablePointer<UInt8>, chromaStride: Int) {
            (self.luma, self.lumaStride, self.chroma, self.chromaStride) = (luma, lumaStride, chroma, chromaStride)
        }
    }

    /// Up to this many pixels the processor does it, well under a millisecond.
    public static let maxPixels = 1 << 16

    public static func isSmall(_ rects: [FrameRect]) -> Bool { rects.reduce(0) { $0 + Int($1.w) * Int($1.h) } <= maxPixels }

    /// Both pictures are `width`×`height`, the 4:2:0 one with half of that in color (rounded up).
    /// Rectangles are cut to the picture.
    public static func apply(_ rects: [FrameRect], from: Planes, to: Planes, width: Int, height: Int) {
        let lastX = (width + 1) / 2 - 1, lastY = (height + 1) / 2 - 1
        for r in rects.compactMap({ $0.clamped(width: width, height: height) }) {
            for y in Int(r.y) ..< r.maxY {
                (to.luma + y * to.lumaStride + Int(r.x)).update(from: from.luma + y * from.lumaStride + Int(r.x), count: Int(r.w))
                // Color samples sit on the even columns, halfway between two rows.
                let far = min(max(y & 1 == 1 ? y / 2 + 1 : y / 2 - 1, 0), lastY)
                let n = from.chroma + y / 2 * from.chromaStride, f = from.chroma + far * from.chromaStride, out = to.chroma + y * to.chromaStride
                for x in Int(r.x) ..< r.maxX {
                    let left = x / 2 * 2, right = min((x + 1) / 2, lastX) * 2
                    for c in 0 ..< 2 {
                        let sum = 3 * (Int(n[left + c]) + Int(n[right + c])) + Int(f[left + c]) + Int(f[right + c])
                        out[2 * x + c] = UInt8((sum + 4) >> 3)
                    }
                }
            }
        }
    }
}

/// When a viewer whose 4:4:4 decoder fails goes back to fast mode. The session goes on either way.
public struct SharpFailures: Equatable, Sendable {
    /// In a row. After fewer the next sharp picture gets a new decoder.
    public static let limit = 3
    private var count = 0

    public init() {}
    public mutating func decoded() { count = 0 }
    /// A sharp frame couldn't be decoded or shown. True: ask for fast mode, for the rest of this connection.
    public mutating func failed() -> Bool {
        count += 1
        return count == Self.limit
    }
}
