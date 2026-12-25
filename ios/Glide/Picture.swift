import AVFoundation
import CoreImage
import CoreMedia
import GlideCore
import GlideKit
import UIKit

extension VideoDecoder: LinkVideo {}
extension SoundPlayer: LinkSound {}

/// Shows decoded pictures at once, on the thread they come on.
final class PictureLayer: @unchecked Sendable {
    let layer = AVSampleBufferDisplayLayer()
    private let lock = NSLock()
    // Under `lock`:
    private var format: CMVideoFormatDescription?
    private var last: CVPixelBuffer?
    private var restore = LayerRestorePolicy()
    /// For the list (`PictureRule`): one that may turn out to show a lock screen, and the last good one, each with the
    /// key of its computer.
    private var taken: (picture: CVPixelBuffer, key: Data)?, good: (picture: CVPixelBuffer, key: Data)?

    init() {
        layer.videoGravity = .resize  // the frame has the picture's shape already
        layer.backgroundColor = CGColor(gray: 0, alpha: 1)
    }

    var hasPicture: Bool { lock.withLock { last != nil } }

    func show(_ pb: CVPixelBuffer) {
        lock.withLock {
            last = pb
            restore.frameShown()
            enqueue(pb)
        }
    }

    /// The app was in the background: the layer may have lost the picture.
    func showAgain() {
        lock.withLock {
            guard let last else { return }
            layer.flush()
            enqueue(last)
        }
    }

    /// The last picture, for a page that has none. nil: there was none.
    func still() -> CGImage? {
        guard let small = lock.withLock({ last }).map(Self.small) else { return nil }
        return Self.context.createCGImage(small, from: small.extent)
    }

    func keep(_ step: PictureRule.Step, of key: Data) {
        lock.withLock {
            if step == .keep, let taken, taken.key == key { good = taken }
            taken = step == .take ? last.map { ($0, key) } : nil
        }
    }

    /// The last good picture as a JPEG.
    func kept() -> (jpeg: Data, key: Data)? {
        guard let good = lock.withLock({ good }), let rgb = CGColorSpace(name: CGColorSpace.sRGB),
              let jpeg = Self.context.jpegRepresentation(of: Self.small(good.picture), colorSpace: rgb) else { return nil }
        return (jpeg, good.key)
    }

    /// Without the graphics card: an app in the background may not use it.
    private static let context = CIContext(options: [.useSoftwareRenderer: true, .cacheIntermediates: false])

    private static func small(_ pb: CVPixelBuffer) -> CIImage {
        let i = CIImage(cvPixelBuffer: pb), k = min(1200 / max(i.extent.width, 1), 1)
        return i.transformed(by: CGAffineTransform(scaleX: k, y: k))
    }

    func clear() {
        lock.withLock {
            last = nil
            layer.flushAndRemoveImage()
        }
    }

    /// Whether to show the last picture again after the layer failed.
    func failed() -> Bool { lock.withLock { restore.layerFailed() } }

    private func enqueue(_ pb: CVPixelBuffer) {
        if layer.status == .failed { layer.flush() }
        guard layer.isReadyForMoreMediaData else { return }
        if format.map({ !CMVideoFormatDescriptionMatchesImageBuffer($0, imageBuffer: pb) }) ?? true {
            format = nil
            CMVideoFormatDescriptionCreateForImageBuffer(allocator: nil, imageBuffer: pb, formatDescriptionOut: &format)
        }
        guard let format else { return }
        var timing = CMSampleTimingInfo(duration: .invalid, presentationTimeStamp: CMClockGetTime(CMClockGetHostTimeClock()), decodeTimeStamp: .invalid)
        var sample: CMSampleBuffer?
        guard CMSampleBufferCreateReadyWithImageBuffer(allocator: nil, imageBuffer: pb, formatDescription: format, sampleTiming: &timing, sampleBufferOut: &sample) == noErr,
              let sample else { return }
        if let all = CMSampleBufferGetSampleAttachmentsArray(sample, createIfNecessary: true) as? [NSMutableDictionary], let first = all.first {
            first[kCMSampleAttachmentKey_DisplayImmediately] = true
        }
        layer.enqueue(sample)
    }
}

/// The other computer's screen and its pointer. Sits in the session, or on a monitor.
@MainActor
final class PictureView: UIView {
    nonisolated let picture = PictureLayer()
    private let pointer = CALayer()
    /// Around the pointer while a tap clicks there.
    private let ring = CAShapeLayer()
    private var hot = CGPoint.zero
    private var pixels = CGSize(width: 1, height: 1)
    private var shapeVisible = true
    private var isStandard = true

    override init(frame: CGRect) {
        super.init(frame: frame)
        backgroundColor = .black
        isUserInteractionEnabled = false
        ring.path = UIBezierPath(ovalIn: CGRect(x: 0, y: 0, width: 44, height: 44)).cgPath
        ring.bounds = CGRect(x: 0, y: 0, width: 44, height: 44)
        ring.fillColor = UIColor.white.withAlphaComponent(0.14).cgColor
        ring.strokeColor = UIColor.white.cgColor
        ring.lineWidth = 2
        (ring.shadowColor, ring.shadowOpacity, ring.shadowRadius, ring.shadowOffset) = (UIColor.black.cgColor, 0.6, 2, .zero)
        ring.opacity = 0
        layer.addSublayer(picture.layer)
        layer.addSublayer(ring)
        layer.addSublayer(pointer)
        setStandardPointer()
        NotificationCenter.default.addObserver(self, selector: #selector(layerFailed), name: .AVSampleBufferDisplayLayerFailedToDecode, object: picture.layer)
    }

    required init?(coder: NSCoder) { nil }

    @objc private nonisolated func layerFailed() {
        guard picture.failed() else { return }
        DispatchQueue.main.async { self.picture.showAgain() }
    }

    func setPointer(_ c: SessionLink.Cursor) {
        switch c {
        case .standard: setStandardPointer()
        case let .visible(v): shapeVisible = v
        case let .shape(w, h, x, y, bgra):
            guard let p = CGDataProvider(data: bgra as CFData),
                  let image = CGImage(width: w, height: h, bitsPerComponent: 8, bitsPerPixel: 32, bytesPerRow: w * 4, space: CGColorSpaceCreateDeviceRGB(),
                                      bitmapInfo: CGBitmapInfo(rawValue: CGImageAlphaInfo.premultipliedFirst.rawValue | CGBitmapInfo.byteOrder32Little.rawValue),
                                      provider: p, decode: nil, shouldInterpolate: true, intent: .defaultIntent) else { return setStandardPointer() }
            isStandard = false
            quietly { pointer.contents = image }
            pixels = CGSize(width: w, height: h)
            hot = CGPoint(x: x, y: y)
        }
    }

    private func setStandardPointer() {
        isStandard = true
        pixels = CGSize(width: 24, height: 32)
        hot = CGPoint(x: 2, y: 2)
        let image = UIGraphicsImageRenderer(size: pixels).image { _ in
            let p = UIBezierPath()
            for (i, q) in [(2, 2), (2, 24), (7.5, 19), (11, 27), (15, 25.3), (11.6, 17.5), (18.5, 17.5)].enumerated() {
                let at = CGPoint(x: q.0, y: q.1)
                if i == 0 { p.move(to: at) } else { p.addLine(to: at) }
            }
            p.close()
            p.lineWidth = 2.5
            p.lineJoinStyle = .round
            UIColor.white.setStroke()
            p.stroke()
            UIColor.black.setFill()
            p.fill()
        }
        quietly { pointer.contents = image.cgImage }
    }

    /// `place` moves the picture there instead of putting it there.
    var glides = false

    /// `rect`: the picture. `at`: the pointer in it, 0...1; nil = don't draw one.
    func place(_ rect: CGRect, content: CGSize, ring aims: Bool, pointer at: CGPoint?) {
        // It comes at once and fades away.
        let ringed = aims && at != nil
        if ringed != (ring.opacity > 0) {
            CATransaction.begin()
            if ringed { CATransaction.setDisableActions(true) } else { CATransaction.setAnimationDuration(0.25) }
            ring.opacity = ringed ? 1 : 0
            CATransaction.commit()
        }
        quietly {
            if picture.layer.frame != rect {
                if glides {
                    let from = picture.layer.presentation() ?? picture.layer
                    let move = CASpringAnimation(perceptualDuration: 0.3, bounce: 0), size = CASpringAnimation(perceptualDuration: 0.3, bounce: 0)
                    (move.keyPath, move.fromValue) = ("position", from.position)
                    (size.keyPath, size.fromValue) = ("bounds", from.bounds)
                    for a in [move, size] {
                        a.duration = a.settlingDuration
                        picture.layer.add(a, forKey: a.keyPath)
                    }
                }
                picture.layer.frame = rect
            }
            guard let at, shapeVisible, content.width > 0 else { pointer.isHidden = true; return }
            // As large as on the other screen, but never too small to find.
            let k = max(rect.width / content.width, isStandard ? 0.75 : 22 / max(pixels.height, 1))
            pointer.isHidden = false
            ring.position = CGPoint(x: rect.minX + at.x * rect.width, y: rect.minY + at.y * rect.height)
            pointer.frame = CGRect(x: rect.minX + at.x * rect.width - hot.x * k, y: rect.minY + at.y * rect.height - hot.y * k, width: pixels.width * k, height: pixels.height * k)
        }
    }

    private func quietly(_ body: () -> Void) {
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        body()
        CATransaction.commit()
    }
}
