import AppKit
import Darwin
import GlideCore

/// Watches the system cursor image and reports shape changes (as BGRA in host pixels).
final class CursorMonitor {
    struct Shape { let id: UInt32; let w: Int; let h: Int; let hotX: Int; let hotY: Int; let bgra: Data }

    /// Called on the main thread. `isNew` = first time this shape id is seen in this session.
    var onShape: ((Shape, _ isNew: Bool) -> Void)?
    private var timer: Timer?
    private let workQueue = DispatchQueue(label: "glide.cursor", qos: .userInitiated)
    private var known: [UInt64: UInt32] = [:]   // FNV-1a 64-bit hash -> id (main thread)
    private var shapes: [UInt32: Shape] = [:]
    private var shapeBytes = 0
    private var current: UInt32?
    private var nextId: UInt32 = 1
    private var sessionGen: UInt64 = 0

    // Short-circuit state (main thread) so unchanged cursors skip CGContext/NSGraphicsContext work.
    private static let currentCursorSeed: (@convention(c) () -> Int32)? = {
        guard let sym = dlsym(UnsafeMutableRawPointer(bitPattern: -2), "CGSCurrentCursorSeed") else { return nil }
        return unsafeBitCast(sym, to: (@convention(c) () -> Int32).self)
    }()
    private static let sRGBColorSpace = CGColorSpace(name: CGColorSpace.sRGB)!
    private var lastSeed: Int32?
    private var lastScale: CGFloat = 0
    private var lastCursor: NSCursor?
    private var lastCGImage: CGImage?
    private var lastHot = NSPoint.zero
    private var lastSize = NSSize.zero

    private let scaleLock = NSLock()
    private var _scale: CGFloat = 1
    var scale: CGFloat {
        get { scaleLock.withLock { _scale } }
        set { scaleLock.withLock { _scale = newValue } }
    }

    /// The displays next to the main one (§13): the image is for the one the pointer is on.
    private var otherScales: [CGDirectDisplayID: CGFloat] = [:]  // scaleLock
    func setScale(_ scale: CGFloat?, of display: CGDirectDisplayID) { scaleLock.withLock { otherScales[display] = scale } }
    private var scaleAtPointer: CGFloat {
        let (main, others) = scaleLock.withLock { (_scale, otherScales) }
        guard !others.isEmpty, let p = CGEvent(source: nil)?.location else { return main }
        return others.first { CGDisplayBounds($0.key).contains(p) }?.value ?? main
    }

    func start() {
        DispatchQueue.main.async { [self] in
            timer?.invalidate()
            timer = Timer.scheduledTimer(withTimeInterval: 1.0 / 30.0, repeats: true) { [weak self] _ in self?.tick() }
            tick()
        }
    }

    func stop() {
        DispatchQueue.main.async { [self] in
            timer?.invalidate(); timer = nil
            clearState()
        }
    }

    /// Forget which shapes the client has (e.g. new connection).
    func resetSession() {
        DispatchQueue.main.async { [self] in clearState() }
    }

    private func clearState() {
        sessionGen &+= 1
        current = nil
        known.removeAll()
        shapes.removeAll()
        shapeBytes = 0
        lastSeed = nil
        lastScale = 0
        lastCursor = nil
        lastCGImage = nil
        lastHot = .zero
        lastSize = .zero
    }

    private func tick() {
        let currentScale = scaleAtPointer
        let seed: Int32?
        if let seedFn = Self.currentCursorSeed {
            let s = seedFn()
            if lastSeed == s && lastScale == currentScale { return }
            seed = s
        } else {
            seed = nil
        }

        guard let cursor = NSCursor.currentSystem else { return }
        let img = cursor.image
        let hot = cursor.hotSpot
        let size = img.size

        var fallbackCGImage: CGImage?
        if seed == nil {
            if cursor === lastCursor && lastScale == currentScale && hot == lastHot && size == lastSize { return }
            let cgImg = img.cgImage(forProposedRect: nil, context: nil, hints: nil)
            if lastScale == currentScale && hot == lastHot && size == lastSize,
               let cgImg, let prevImg = lastCGImage, cgImg === prevImg {
                return
            }
            fallbackCGImage = cgImg
        }

        let w = max(1, Int((size.width * currentScale).rounded()))
        let h = max(1, Int((size.height * currentScale).rounded()))
        guard w <= 256, h <= 256 else { return }

        // Only reached when the cursor actually changed (the seed / identity checks above return
        // early otherwise), so a fresh buffer per change is cheap; it becomes the Shape's bitmap
        // when the shape is new. (A recycled pool would CoW-copy once the buffer is handed off.)
        var buf = Data(count: w * h * 4)
        let ok = buf.withUnsafeMutableBytes { p -> Bool in
            guard let ctx = CGContext(data: p.baseAddress, width: w, height: h, bitsPerComponent: 8, bytesPerRow: w * 4,
                                      space: Self.sRGBColorSpace,
                                      bitmapInfo: CGImageAlphaInfo.premultipliedFirst.rawValue | CGBitmapInfo.byteOrder32Little.rawValue)
            else { return false }
            let nsctx = NSGraphicsContext(cgContext: ctx, flipped: false)
            NSGraphicsContext.saveGraphicsState()
            NSGraphicsContext.current = nsctx
            img.draw(in: NSRect(x: 0, y: 0, width: w, height: h), from: .zero, operation: .copy, fraction: 1)
            NSGraphicsContext.restoreGraphicsState()
            return true
        }
        guard ok else { return }

        lastSeed = seed
        lastScale = currentScale
        if seed == nil {
            lastCursor = cursor
            lastCGImage = fallbackCGImage
            lastHot = hot
            lastSize = size
        }

        let gen = sessionGen
        let hotX = max(0, min(w - 1, Int((hot.x * currentScale).rounded())))
        let hotY = max(0, min(h - 1, Int((hot.y * currentScale).rounded())))

        // Move un-premultiplication and hashing off the main thread.
        // The box takes the only reference to the bitmap (`buf` is emptied), so the conversion
        // really happens in place instead of copy-on-write.
        let box = PixelBox(buf)
        buf = Data()
        workQueue.async { [weak self] in
            let hash = Self.unpremultiplyAndHash(&box.data, w: w, h: h, hotKeyX: hotX, hotKeyY: hotY)
            guard let self else { return }
            DispatchQueue.main.async {
                self.finishProcessed(gen: gen, hash: hash, w: w, h: h, hotX: hotX, hotY: hotY, buf: box.data)
            }
        }
    }

    private func finishProcessed(gen: UInt64, hash: UInt64, w: Int, h: Int, hotX: Int, hotY: Int, buf: Data) {
        guard gen == sessionGen else { return }
        if let id = known[hash] {
            if id != current { current = id; onShape?(shapes[id]!, false) }
            return
        }
        if shapes.count >= ViewerCursorCache.maxShapes || shapeBytes + buf.count > ViewerCursorCache.maxBytes {
            known.removeAll()
            shapes.removeAll()
            shapeBytes = 0
        }
        let id = nextId; nextId &+= 1
        let shape = Shape(id: id, w: w, h: h, hotX: hotX, hotY: hotY, bgra: buf)
        known[hash] = id
        shapes[id] = shape
        shapeBytes += buf.count
        current = id
        onShape?(shape, true)
    }

    /// Un-premultiplies premultiplied BGRA pixels in place and returns a 64-bit FNV-1a hash
    /// over the pixels and cursor geometry for local shape deduplication.
    static func unpremultiplyAndHash(_ buf: inout Data, w: Int, h: Int, hotKeyX: Int, hotKeyY: Int) -> UInt64 {
        var hash: UInt64 = 0xcbf2_9ce4_8422_2325
        let prime: UInt64 = 0x0000_0100_0000_01b3
        buf.withUnsafeMutableBytes { (p: UnsafeMutableRawBufferPointer) in
            let b = p.bindMemory(to: UInt8.self)
            var i = 0
            let count = b.count
            while i < count {
                let a = Int(b[i + 3])
                if a > 0 && a < 255 {
                    b[i] = UInt8(min(255, Int(b[i]) * 255 / a))
                    b[i + 1] = UInt8(min(255, Int(b[i + 1]) * 255 / a))
                    b[i + 2] = UInt8(min(255, Int(b[i + 2]) * 255 / a))
                }
                hash = (hash ^ UInt64(b[i])) &* prime
                hash = (hash ^ UInt64(b[i + 1])) &* prime
                hash = (hash ^ UInt64(b[i + 2])) &* prime
                hash = (hash ^ UInt64(b[i + 3])) &* prime
                i += 4
            }
        }
        withUnsafeBytes(of: (w, h, hotKeyX, hotKeyY)) { meta in
            for byte in meta {
                hash = (hash ^ UInt64(byte)) &* prime
            }
        }
        return hash
    }
}

/// Moves a bitmap to the work queue without a second reference (see `CursorMonitor.tick`).
private final class PixelBox: @unchecked Sendable {
    var data: Data
    init(_ d: Data) { data = d }
}
