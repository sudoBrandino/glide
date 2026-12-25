import CoreVideo
import Foundation
import GlideCore
import Metal
import VideoToolbox

/// Turns the host's video into finished pictures: the 4:2:0 base layer and, in hybrid mode, the
/// 4:4:4 sharp layer (PROTOCOL.md §3.1). `CanvasOrder` decides what is shown; whole pictures of
/// either layer go out as they were decoded, and only a patch on a sharp picture is put together
/// here, on the graphics card (`SharpCanvas`).
///
/// VideoToolbox, CoreVideo and Metal only: the iPhone and iPad app can use it as it is.
final class PictureDecoder: @unchecked Sendable {
    /// A picture to show, in order: 4:2:0 or 4:4:4, always tagged with the same colors. `decodeUs`: how
    /// long it took to decode. On a VideoToolbox or Metal thread.
    var onFrame: ((_ picture: CVPixelBuffer, _ decodeUs: UInt64, _ arrival: FrameArrival) -> Void)?
    /// The base layer can't go on without a new keyframe.
    var onError: ((String) -> Void)?
    /// A sharp picture couldn't be decoded or shown; the soft one is still there. `giveUp`: it keeps
    /// failing, so ask the host for fast mode, else for a keyframe (the sharp layer follows it).
    var onSharpError: ((_ why: String, _ giveUp: Bool) -> Void)?

    let base = VideoDecoder()
    let sharp: VideoDecoder?
    private let canvas: SharpCanvas?
    private let lock = NSLock()
    // Under `lock`:
    private var order = CanvasOrder<CVPixelBuffer>()
    private var failures = SharpFailures()
    private var size = (w: 0, h: 0)
    /// What is on screen now, to copy patches onto.
    private var shown: SharpCanvas.Picture? { didSet { spare = nil } }
    /// A second copy of `shown`, made ahead of time while sharp pixels are on screen: a small change is
    /// written into it and shown at once, instead of after the graphics card has copied the whole picture.
    private var spare: SharpCanvas.Picture?
    private var copying = false
    /// Counts pictures handed out, so one that the graphics card finishes late can't cover a newer one.
    private var made = 0, delivered = 0
    /// The last one that wasn't put together from what was on screen before.
    private var whole = 0
    /// Patches the graphics card is working on. Past `maxBusy` further ones are collected in `owed` and
    /// made together: a host that sends them faster than that can't fill Metal's queue, which would
    /// block here with `lock` held.
    private var busy = 0
    private static let maxBusy = 2
    private var owed: (from: CVPixelBuffer, rects: [FrameRect], took: UInt64, arrival: FrameArrival)?

    /// `sharp`: take the sharp layer too (the ClientHello asked for hybrid mode).
    init(sharp: Bool, hardwareOnly: Bool = true) {
        canvas = sharp ? SharpCanvas() : nil
        self.sharp = sharp ? VideoDecoder(chroma: .yuv444, hardwareOnly: hardwareOnly) : nil
        base.onError = { [weak self] in self?.onError?($0) }
        self.sharp?.onError = { [weak self] in self?.sharpFailed($0) }
    }

    /// A new stream configuration: whatever is still being decoded isn't shown.
    func reset(_ cfg: VideoConfig) {
        lock.withLock {
            order.reset()
            forgetPictures()
            size = (Int(cfg.width), Int(cfg.height))
        }
        base.reset(codec: cfg.codec)
        sharp?.reset(codec: .hevc)
    }

    /// See `VideoBacklog.mayWait`.
    var mayWait: Bool {
        get { base.mayWait }
        set { base.mayWait = newValue; sharp?.mayWait = newValue }
    }

    /// The base layer left pictures out and waits for a keyframe (`onError` has said so before).
    var needsKeyframe: Bool { base.needsKeyframe }

    /// `keyframe`: of its own layer; every sharp frame is one. `rects`: the parts of a base frame that
    /// changed; nil = all of it.
    func decode(_ annexB: Data, sharp isSharp: Bool, keyframe: Bool, rects: [FrameRect]?, _ arrival: FrameArrival) {
        if isSharp {
            guard let sharp else { return }
            let seq = lock.withLock { order.arrived(sharp: true, rects: nil) }
            sharp.decode(annexB, keyframe: true, wanted: { [weak self] in self?.lock.withLock { self?.order.isWanted(seq) ?? false } ?? false }) { [weak self] pb, took in
                self?.sharpDecoded(pb, seq, took, arrival)
            }
        } else {
            let (seq, changed) = lock.withLock {
                let r = rects.map { FrameRect.limited($0, width: size.w, height: size.h) }
                return (order.arrived(sharp: false, rects: r), r)
            }
            base.decode(annexB, keyframe: keyframe, wanted: nil) { [weak self] pb, took in
                guard let self, let pb else { return }
                self.lock.withLock { self.perform(self.order.decoded(base: pb, seq, rects: changed), took, arrival) }
            }
        }
    }

    func invalidate() {
        lock.withLock {
            order.reset()
            forgetPictures()
        }
        base.invalidate()
        sharp?.invalidate()
    }

    private func forgetPictures() {
        (shown, owed) = (nil, nil)
        (delivered, whole) = (made, made)
    }

    /// Sharp pixels are on screen.
    var showsSharp: Bool { lock.withLock { order.showsSharp } }

    private func sharpDecoded(_ pb: CVPixelBuffer?, _ seq: Int, _ took: UInt64, _ arrival: FrameArrival) {
        lock.lock()
        guard let pb else {
            order.failed(sharp: seq)
            return lock.unlock()
        }
        guard CVPixelBufferGetWidth(pb) == size.w, CVPixelBufferGetHeight(pb) == size.h,
              CVPixelBufferGetPixelFormatType(pb) == VideoDecoder.pixelFormat(.yuv444) else {
            order.failed(sharp: seq)
            lock.unlock()
            return sharpFailed("picture of the wrong size or kind")
        }
        failures.decoded()
        perform(order.decoded(sharp: pb, seq), took, arrival)
        lock.unlock()
    }

    private func sharpFailed(_ why: String) {
        let giveUp = lock.withLock { failures.failed() }
        onSharpError?(why, giveUp)
    }

    /// Under `lock`, which also keeps the pictures in order.
    private func perform(_ step: CanvasOrder<CVPixelBuffer>.Step, _ took: UInt64, _ arrival: FrameArrival) {
        switch step {
        case .none: break
        case let .show(pb): show(pb, took, arrival)
        case let .patch(from, rects): patch(from, rects, took, arrival)
        case let .merge(on, from, rects):
            (shown, owed, whole) = (.init(on), nil, made)
            patch(from, rects, took, arrival)
        }
    }

    private func show(_ pb: CVPixelBuffer, _ took: UInt64, _ arrival: FrameArrival) {
        (shown, owed) = (order.showsSharp ? .init(pb) : nil, nil)
        made += 1
        whole = made
        deliver(pb, made, took, arrival)
        makeSpare()
    }

    private func makeSpare() {
        guard !copying, busy == 0, let of = shown, spare == nil, let canvas else { return }
        copying = canvas.patch(of, with: of.buffer, rects: [], done: { [weak self] pb in
            guard let self else { return }
            self.lock.withLock {
                self.copying = false
                guard let pb else { return }
                // Another picture is on screen by now: that one is copied instead.
                if self.shown === of { self.spare = .init(pb) } else { self.makeSpare() }
            }
        }) != nil
    }

    private func patch(_ from: CVPixelBuffer, _ rects: [FrameRect], _ took: UInt64, _ arrival: FrameArrival) {
        guard busy < Self.maxBusy else {
            // The newer picture has what the older rectangles held, too.
            let all = FrameRect.limited((owed?.rects ?? []) + rects, width: size.w, height: size.h)
            owed = (from, all, took, arrival)
            return
        }
        if busy == 0, let next = spare, SoftPatch.isSmall(rects), SharpCanvas.write(rects, of: from, onto: next.buffer) {
            shown = next
            made += 1
            deliver(next.buffer, made, took, arrival)
            return makeSpare()
        }
        made += 1
        busy += 1
        let n = made
        guard let shown, let canvas, let new = canvas.patch(shown, with: from, rects: rects, done: { [weak self] pb in
            guard let self else { return }
            self.lock.withLock {
                self.busy -= 1
                if let pb { self.deliver(pb, n, took, arrival) } else { self.loseCanvas(n, took, arrival) }
                guard let o = self.owed else { return self.makeSpare() }
                self.owed = nil
                self.patch(o.from, o.rects, o.took, o.arrival)
            }
        }) else {
            busy -= 1
            return loseCanvas(n, took, arrival)
        }
        self.shown = new
    }

    /// Picture `n` can't be made: back to the soft one, unless a whole picture has replaced it already.
    private func loseCanvas(_ n: Int, _ took: UInt64, _ arrival: FrameArrival) {
        guard n > whole, let pb = order.dropSharp() else { return }
        show(pb, took, arrival)
        // Not from here: the lock is held.
        DispatchQueue.global(qos: .userInitiated).async { [weak self] in self?.onSharpError?("the graphics card can't put pictures together", true) }
    }

    private func deliver(_ pb: CVPixelBuffer, _ n: Int, _ took: UInt64, _ arrival: FrameArrival) {
        guard n > delivered else { return }
        delivered = n
        PictureColor.tag(pb)
        onFrame?(pb, took, arrival)
    }
}

/// One set of color tags for every picture. macOS converts by them, and the two layers' streams (or
/// two hosts) don't have to carry the same ones: a different tag would change every color a little
/// whenever the picture turns sharp.
enum PictureColor {
    /// The numbers in the picture are the host's screen pixels, so sRGB like any image of a screen: with
    /// the curve of BT.709 for camera pictures, dark and middle tones come out too light.
    static let transfer = kCVImageBufferTransferFunction_sRGB

    static func tag(_ pb: CVPixelBuffer) {
        CVBufferRemoveAttachment(pb, kCVImageBufferCGColorSpaceKey)
        CVBufferRemoveAttachment(pb, kCVImageBufferICCProfileKey)
        CVBufferSetAttachment(pb, kCVImageBufferYCbCrMatrixKey, kCVImageBufferYCbCrMatrix_ITU_R_709_2, .shouldPropagate)
        CVBufferSetAttachment(pb, kCVImageBufferColorPrimariesKey, kCVImageBufferColorPrimaries_ITU_R_709_2, .shouldPropagate)
        CVBufferSetAttachment(pb, kCVImageBufferTransferFunctionKey, transfer, .shouldPropagate)
        CVBufferSetAttachment(pb, kCVImageBufferChromaLocationTopFieldKey, kCVImageBufferChromaLocation_Left, .shouldPropagate)
    }
}

/// Copies parts of a 4:2:0 picture onto a 4:4:4 one. It stays in the video's own Y'CbCr, so a pixel is
/// copied or left alone, never converted: brightness is exact, and color is only spread from 4:2:0 to
/// every pixel (`chroma` below).
final class SharpCanvas: @unchecked Sendable {
    /// A 4:4:4 picture. The textures are made once and used for writing and then for reading, so Metal
    /// itself makes the next patch wait for this one.
    final class Picture: @unchecked Sendable {
        let buffer: CVPixelBuffer
        fileprivate var planes: [CVMetalTexture] = []
        init(_ buffer: CVPixelBuffer) { self.buffer = buffer }
    }

    private static let shader = """
    #include <metal_stdlib>
    using namespace metal;

    // `at`: the rectangle's corner. Color samples of 4:2:0 sit on the even columns, halfway between two
    // rows. In whole numbers, so every graphics card gives the same result.
    static int2 sample(texture2d<float, access::read> t, int x, int y) { return int2(round(t.read(uint2(x, y)).rg * 255.0)); }

    kernel void chroma(texture2d<float, access::read> from [[texture(0)]],
                       texture2d<float, access::write> to [[texture(1)]],
                       constant uint2 &at [[buffer(0)]], uint2 id [[thread_position_in_grid]]) {
        int2 p = int2(id + at), last = int2(from.get_width(), from.get_height()) - 1;
        int near = min(p.y / 2, last.y), far = clamp((p.y & 1) ? p.y / 2 + 1 : p.y / 2 - 1, 0, last.y);
        int left = min(p.x / 2, last.x), right = min((p.x + 1) / 2, last.x);
        int2 sum = 3 * (sample(from, left, near) + sample(from, right, near)) + sample(from, left, far) + sample(from, right, far);
        to.write(float4(float2((sum + 4) >> 3) / 255.0, 0, 1), id + at);
    }
    """

    private let device: MTLDevice
    private let queue: MTLCommandQueue
    private let chroma: MTLComputePipelineState
    private let textures: CVMetalTextureCache
    private var pool: CVPixelBufferPool?
    private var poolSize = (w: 0, h: 0)

    /// nil: no graphics card that can do it.
    init?() {
        guard let device = MTLCreateSystemDefaultDevice(), let queue = device.makeCommandQueue(),
              let library = try? device.makeLibrary(source: Self.shader, options: nil), let f = library.makeFunction(name: "chroma"),
              let chroma = try? device.makeComputePipelineState(function: f) else { return nil }
        var cache: CVMetalTextureCache?
        let usage = [kCVMetalTextureUsage: MTLTextureUsage([.shaderRead, .shaderWrite]).rawValue] as CFDictionary
        guard CVMetalTextureCacheCreate(nil, nil, device, usage, &cache) == kCVReturnSuccess, let cache else { return nil }
        self.device = device
        self.queue = queue
        self.chroma = chroma
        textures = cache
        queue.label = "glide.viewer.canvas"
    }

    /// A new picture: `under` with `rects` of the 4:2:0 picture `from` on top. It can be used as `under`
    /// right away; `done` is called with its pixels once they are there, or with nil. No `rects`: a plain
    /// copy. nil: it can't be made.
    func patch(_ under: Picture, with from: CVPixelBuffer, rects: [FrameRect], done: @escaping (CVPixelBuffer?) -> Void) -> Picture? {
        let w = CVPixelBufferGetWidth(under.buffer), h = CVPixelBufferGetHeight(under.buffer)
        guard CVPixelBufferGetWidth(from) == w, CVPixelBufferGetHeight(from) == h, let buffer = newBuffer(w, h) else { return nil }
        let new = Picture(buffer), soft = Picture(from)
        guard let u = planes(under), let n = planes(new), let s = planes(soft), let commands = queue.makeCommandBuffer() else { return nil }

        guard let blit = commands.makeBlitCommandEncoder() else { return nil }
        for (a, b) in zip(u, n) { blit.copy(from: a, to: b) }
        let parts = rects.compactMap { $0.clamped(width: w, height: h) }
        for r in parts {
            let at = MTLOrigin(x: Int(r.x), y: Int(r.y), z: 0)
            blit.copy(from: s[0], sourceSlice: 0, sourceLevel: 0, sourceOrigin: at, sourceSize: MTLSize(width: Int(r.w), height: Int(r.h), depth: 1),
                      to: n[0], destinationSlice: 0, destinationLevel: 0, destinationOrigin: at)
        }
        blit.endEncoding()
        if !parts.isEmpty {
            guard let compute = commands.makeComputeCommandEncoder() else { return nil }
            compute.setComputePipelineState(chroma)
            compute.setTexture(s[1], index: 0)
            compute.setTexture(n[1], index: 1)
            let group = MTLSize(width: chroma.threadExecutionWidth, height: chroma.maxTotalThreadsPerThreadgroup / chroma.threadExecutionWidth, depth: 1)
            for r in parts {
                var at = SIMD2<UInt32>(UInt32(r.x), UInt32(r.y))
                compute.setBytes(&at, length: MemoryLayout.size(ofValue: at), index: 0)
                compute.dispatchThreads(MTLSize(width: Int(r.w), height: Int(r.h), depth: 1), threadsPerThreadgroup: group)
            }
            compute.endEncoding()
        }
        commands.addCompletedHandler { c in
            // The pictures (and their textures) live until the graphics card is done with them.
            withExtendedLifetime((under, soft, new)) { done(c.status == .completed ? new.buffer : nil) }
        }
        commands.commit()
        return new
    }

    /// The same with the processor, right away, into a picture that nobody else uses. False: it can't
    /// be written to, and nothing was.
    static func write(_ rects: [FrameRect], of from: CVPixelBuffer, onto to: CVPixelBuffer) -> Bool {
        let w = CVPixelBufferGetWidth(to), h = CVPixelBufferGetHeight(to)
        guard CVPixelBufferGetWidth(from) == w, CVPixelBufferGetHeight(from) == h, CVPixelBufferLockBaseAddress(from, .readOnly) == kCVReturnSuccess else { return false }
        defer { CVPixelBufferUnlockBaseAddress(from, .readOnly) }
        guard CVPixelBufferLockBaseAddress(to, []) == kCVReturnSuccess else { return false }
        defer { CVPixelBufferUnlockBaseAddress(to, []) }
        func planes(_ pb: CVPixelBuffer) -> SoftPatch.Planes? {
            guard let y = CVPixelBufferGetBaseAddressOfPlane(pb, 0), let c = CVPixelBufferGetBaseAddressOfPlane(pb, 1) else { return nil }
            return .init(luma: y.assumingMemoryBound(to: UInt8.self), lumaStride: CVPixelBufferGetBytesPerRowOfPlane(pb, 0),
                         chroma: c.assumingMemoryBound(to: UInt8.self), chromaStride: CVPixelBufferGetBytesPerRowOfPlane(pb, 1))
        }
        guard let a = planes(from), let b = planes(to) else { return false }
        SoftPatch.apply(rects, from: a, to: b, width: w, height: h)
        return true
    }

    private func planes(_ p: Picture) -> [MTLTexture]? {
        if p.planes.isEmpty {
            for (i, format) in [MTLPixelFormat.r8Unorm, .rg8Unorm].enumerated() {
                var t: CVMetalTexture?
                let w = CVPixelBufferGetWidthOfPlane(p.buffer, i), h = CVPixelBufferGetHeightOfPlane(p.buffer, i)
                guard CVMetalTextureCacheCreateTextureFromImage(nil, textures, p.buffer, nil, format, w, h, i, &t) == kCVReturnSuccess, let t else {
                    p.planes = []
                    return nil
                }
                p.planes.append(t)
            }
        }
        let made = p.planes.compactMap(CVMetalTextureGetTexture)
        return made.count == 2 ? made : nil
    }

    private func newBuffer(_ w: Int, _ h: Int) -> CVPixelBuffer? {
        if pool == nil || poolSize != (w, h) {
            let attrs: [CFString: Any] = [
                kCVPixelBufferPixelFormatTypeKey: VideoDecoder.pixelFormat(.yuv444),
                kCVPixelBufferWidthKey: w, kCVPixelBufferHeightKey: h,
                kCVPixelBufferIOSurfacePropertiesKey: [String: Any](),
                kCVPixelBufferMetalCompatibilityKey: true,
            ]
            pool = nil
            guard CVPixelBufferPoolCreate(nil, nil, attrs as CFDictionary, &pool) == kCVReturnSuccess else { return nil }
            poolSize = (w, h)
        }
        guard let pool else { return nil }
        var pb: CVPixelBuffer?
        CVPixelBufferPoolCreatePixelBuffer(nil, pool, &pb)
        return pb
    }
}

/// Whether this device shows the sharp layer. Only a picture that was really decoded counts: a clip
/// with columns of one pixel in red and blue, which 4:2:0 would mix, has to come out of the graphics
/// card's own decoder in both colors (the processor would need too long for a whole screen).
final class SharpSupport: @unchecked Sendable {
    static let shared = SharpSupport()
    private let done = DispatchGroup()
    private let lock = NSLock()
    private var started = false
    private var why: String?

    /// Finds out in the background, once.
    func start() {
        guard lock.withLock({ defer { started = true }; return !started }) else { return }
        done.enter()
        Self.check(hardwareOnly: true) { problem in
            self.lock.withLock { self.why = problem }
            viewerLog(problem.map { "sharp text: not on this computer (\($0))" } ?? "sharp text: this computer decodes HEVC 4:4:4")
            self.done.leave()
        }
    }

    /// False while there is no answer: fast mode works everywhere.
    var isAvailable: Bool {
        start()
        return done.wait(timeout: .now()) == .success && lock.withLock { why == nil }
    }

    /// Calls `then` on the main queue once there is an answer, or after `seconds` without one. The very
    /// first picture after the app starts can take the decoder most of a second.
    func whenKnown(atMost seconds: Double, _ then: @escaping () -> Void) {
        start()
        var called = false  // main queue only
        let once = {
            guard !called else { return }
            called = true
            then()
        }
        done.notify(queue: .main, execute: once)
        DispatchQueue.main.asyncAfter(deadline: .now() + seconds, execute: once)
    }

    /// There is an answer.
    var isKnown: Bool {
        start()
        return done.wait(timeout: .now()) == .success
    }

    /// `result`: nil if it works, else what doesn't.
    static func check(hardwareOnly: Bool, _ result: @escaping (String?) -> Void) {
        guard SharpCanvas() != nil else { return result("no Metal") }
        guard let clip = Data(base64Encoded: SharpClip.base64) else { return result("no clip") }
        let decoder = VideoDecoder(chroma: .yuv444, hardwareOnly: hardwareOnly)
        let answer = Answer()
        let finish = { (problem: String?) in
            guard answer.first() else { return }
            decoder.invalidate()
            result(problem)
        }
        decoder.onError = { answer.error = $0 }
        decoder.decode(clip, keyframe: true, wanted: nil) { pb, _ in
            if let pb { finish(SharpClip.problem(pb)) } else { finish(answer.error ?? "no picture") }
        }
        DispatchQueue.global().asyncAfter(deadline: .now() + 5) { finish("no answer from the decoder") }
    }

    private final class Answer: @unchecked Sendable {
        private let lock = NSLock()
        private var given = false
        private var why: String?
        var error: String? {
            get { lock.withLock { why } }
            set { lock.withLock { why = newValue } }
        }
        func first() -> Bool { lock.withLock { defer { given = true }; return !given } }
    }
}

/// One HEVC 4:4:4 keyframe, 320×192: red on even columns, blue on odd ones. Made by
/// `tools/make_hybrid_stream.py --clip`.
enum SharpClip {
    static let base64 = """
    AAAAAUABDAH//wQIAAADAJ4IAAADAAA8koCQAAAAAUIBAQQIAAADAJ4IAAADAAA8kAFBAYLLJUkmVzUBAQEEAAADAAQAAAMA8CAAAAABRAHBcoYMRiQAAAEoAa8P2LgkEeClZ6VdraZJXydNz1KyT3OTrgHVyMP1
    ejosC9m4ZhxGvfhCYfg1vezxp3/Q/gOXKd5hQ9sKY+49uQS4bwucQlD3tdldMNZGXqjCYHQ0Kaurp9XK3y9uq+YwTqAfm7UzguKNnDh4rsql9XR9MPabJ8aHTHhUZrg5gVOOuSW7fcjRXLYhMOK+05sPjy31lrxZ
    M92e6+3yGGackq+sI6DyEZNkfu4hkOmRKiOMauhkOTLSTLIWmKj0fW08pRNEBLiw4s3qRfPjAJx9Xc3WS/q++dbVjFi4fTVcFcQFdtt2lTENeTgYIaKv90m9crkJ7NgVIgeMl1eLg5w9mebXq3ISrLTYIfdpJOJC
    sMceOZvVH7qr4tm9WIVKeRRW4267/sT7tY1b+u/uD4uB3D63DuoBFDwm2bykiBH0DFFAQYyupvCU7wcqhGFlkp9JljV2wauyC87GsPfSYPpl+I0j3rs+ET0N77XFez/gq7Ko+uop3WkX5OZGsoXCs41zJskwerN2
    oPiuoqGyE3JCtD//6hbcW+DcTNlXPcV/rX1PqaFzkrZIHCnEMf/nMg6QkCX3TTLs18cg+CvQQFMPjrrz6W2wJpd6jHQe5t9V9CfXui3byTvvx4tQDmf8FbEanzqbLQgRGCn3tSAKoAEYewpW+gupMxy9w9aWMQh4
    cxd9vxBeefsgdGtlxM5Recypr7KL76GII6c3lNrZVcUyEfJG2KgnyTsKmAU7Ho595c38zRhk/7gXxUaYN/CX+YfJWolha8cegZAamO6HwMg+bqsM8jTl8tATqpDEr3H/GP9mZWFfqJTzCoH6xOlBIIVB6AgDYGr/
    zNUgvq3CWsyA5zimiVJl1Miv5B45yaqBZWZVZKrjKVCoXcMNBtZOxjYeSLtB448c8cpXyVsJBs7Cg1akoUBuMSSSMNV2VKgfqurbHWVXpf1BN6dPet8nUcAUs/vg9uwWBCZ38QPLnZZ3OYU+I5UO7GShIl4nc3RP
    FcxLsszibh+GsBSeUgUeSJaMIiMvfgJJZ5zOPshDNfuAILfDcTzlenK04Kcpaj/4tR7q0Hm2U9BDx6VcCtyGbrWwECpwMQUOaSowXDFPxQAaOzkSAIgG0nmnE10yWafBWXkNXnQB5q6+5/iQ4VOaBmWpS5Z18pk4
    5haJ9k91YrNp/yhPpVC/CLVL1AQdj8yLB8l1tTy4WpXzX24LZ1ylKaRCDdeEfNcgOc7bw3+f+Q6pidPjD349zeoF72MF89zmtU3xx59a5/g6WMPEJhh/S2nDk3fPOOPHQKsh7CPnqOXZslgchqxshRYQTy+TqZJQ
    mJTlLUIEWXPzGA7+0j4VEvylQRegttLWgQ0EAf3oIi+hF+ite3MyBKGYRZw+qsH04mua7HZwit8XV50NYFaxs0JqplnvfkNqC3rVvzovb/CIBrRmF4EVpTiHIqEEljhH2Iy8WCpfmoAAAAMAABzlu6AlDYAAO8dG
    AKPoAKDGYArlACoFQOFon8gIgAy2A5KNMAANUAeJAA0mQBNXAFIYARYACTgw
    """.replacingOccurrences(of: "\n", with: "")

    static func problem(_ pb: CVPixelBuffer) -> String? {
        guard CVPixelBufferGetWidth(pb) == 320, CVPixelBufferGetHeight(pb) == 192, CVPixelBufferGetPixelFormatType(pb) == VideoDecoder.pixelFormat(.yuv444) else {
            return "another kind of picture"
        }
        guard CVPixelBufferLockBaseAddress(pb, .readOnly) == kCVReturnSuccess else { return "unreadable picture" }
        defer { CVPixelBufferUnlockBaseAddress(pb, .readOnly) }
        guard let y = CVPixelBufferGetBaseAddressOfPlane(pb, 0)?.assumingMemoryBound(to: UInt8.self),
              let c = CVPixelBufferGetBaseAddressOfPlane(pb, 1)?.assumingMemoryBound(to: UInt8.self) else { return "unreadable picture" }
        // Y, Cb, Cr of the two colors, within what the encoder may change.
        let colors = [(63, 102, 240), (32, 240, 118)]
        for row in stride(from: 0, to: 192, by: 5) {
            let l = y + row * CVPixelBufferGetBytesPerRowOfPlane(pb, 0), m = c + row * CVPixelBufferGetBytesPerRowOfPlane(pb, 1)
            for x in 0 ..< 320 {
                let want = colors[x % 2]
                if abs(Int(l[x]) - want.0) > 6 || abs(Int(m[2 * x]) - want.1) > 6 || abs(Int(m[2 * x + 1]) - want.2) > 6 { return "mixed colors" }
            }
        }
        return nil
    }
}
