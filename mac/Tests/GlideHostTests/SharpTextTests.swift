import CoreVideo
import CryptoKit
import Foundation
import GlideCore
import Testing
@testable import glide_host

// MARK: The sharp 4:4:4 layer in the viewer (PROTOCOL.md §3.1)

/// Planes of a picture without the padding at the end of each row.
private func planes(_ pb: CVPixelBuffer) -> [[UInt8]] {
    CVPixelBufferLockBaseAddress(pb, .readOnly)
    defer { CVPixelBufferUnlockBaseAddress(pb, .readOnly) }
    return (0 ..< 2).map { i in
        let w = CVPixelBufferGetWidthOfPlane(pb, i) * (i + 1), h = CVPixelBufferGetHeightOfPlane(pb, i)
        let base = CVPixelBufferGetBaseAddressOfPlane(pb, i)!.assumingMemoryBound(to: UInt8.self), stride = CVPixelBufferGetBytesPerRowOfPlane(pb, i)
        return (0 ..< h).flatMap { UnsafeBufferPointer(start: base + $0 * stride, count: w) }
    }
}

private func picture(_ chroma: Chroma, _ w: Int, _ h: Int, _ value: (_ plane: Int, _ byte: Int, _ row: Int) -> UInt8) -> CVPixelBuffer {
    var pb: CVPixelBuffer?
    let attrs = [kCVPixelBufferIOSurfacePropertiesKey: [String: Any](), kCVPixelBufferMetalCompatibilityKey: true] as [CFString: Any]
    CVPixelBufferCreate(nil, w, h, VideoDecoder.pixelFormat(chroma), attrs as CFDictionary, &pb)
    CVPixelBufferLockBaseAddress(pb!, [])
    defer { CVPixelBufferUnlockBaseAddress(pb!, []) }
    for i in 0 ..< 2 {
        let base = CVPixelBufferGetBaseAddressOfPlane(pb!, i)!.assumingMemoryBound(to: UInt8.self), stride = CVPixelBufferGetBytesPerRowOfPlane(pb!, i)
        for y in 0 ..< CVPixelBufferGetHeightOfPlane(pb!, i) { for x in 0 ..< CVPixelBufferGetWidthOfPlane(pb!, i) * (i + 1) { base[y * stride + x] = value(i, x, y) } }
    }
    return pb!
}

private struct Recording {
    struct Screen: Decodable { let chroma: String, y: String, c: String }
    struct Screens: Decodable { let width: Int, height: Int, screens: [Screen?] }
    let messages: [HostMessage]
    let screens: [Screen?]

    init() throws {
        let dir = URL(fileURLWithPath: #filePath).deletingLastPathComponent().appendingPathComponent("Streams")
        screens = try JSONDecoder().decode(Screens.self, from: Data(contentsOf: dir.appendingPathComponent("hybrid.json"))).screens
        let d = try Data(contentsOf: dir.appendingPathComponent("hybrid.glidestream"))
        var out: [HostMessage] = [], at = 0
        while at + 4 <= d.count {
            let n = (0 ..< 4).reduce(0) { $0 | Int(d[at + $1]) << (8 * $1) }
            out.append(try HostMessage.decode(d.subdata(in: at + 4 ..< at + 4 + n)))
            at += 4 + n
        }
        messages = out
    }

    static func matches(_ pb: CVPixelBuffer, _ s: Screen) -> Bool {
        let p = planes(pb).map { SHA256.hash(data: $0).map { String(format: "%02x", $0) }.joined() }
        return CVPixelBufferGetPixelFormatType(pb) == VideoDecoder.pixelFormat(s.chroma == "4:4:4" ? .yuv444 : .yuv420) && p == [s.y, s.c]
    }
}

/// Collects what a decoder shows.
private final class Screen: @unchecked Sendable {
    private let lock = NSLock()
    private var last: CVPixelBuffer?
    private var n = 0
    private var words: [String] = []
    var picture: CVPixelBuffer? { lock.withLock { last } }
    var count: Int { lock.withLock { n } }
    var errors: [String] { lock.withLock { words } }
    func show(_ pb: CVPixelBuffer) { lock.withLock { last = pb; n += 1 } }
    func failed(_ why: String) { lock.withLock { words.append(why) } }

    func wait(_ what: @Sendable (Screen) -> Bool) async -> Bool {
        for _ in 0 ..< 1000 {
            if what(self) { return true }
            try? await Task.sleep(for: .milliseconds(10))
        }
        return what(self)
    }
}

/// Virtual Macs have no video decoder of their own: here the processor's counts too.
private let decodes444: Bool = {
    let done = DispatchSemaphore(value: 0)
    nonisolated(unsafe) var problem: String?
    SharpSupport.check(hardwareOnly: false) { problem = $0; done.signal() }
    done.wait()
    print("4:4:4 on this Mac: \(problem ?? "works")")
    return problem == nil
}()
private let hasMetal = SharpCanvas() != nil

@Suite(.serialized) struct SharpTextTests {
    private func feed(_ m: HostMessage, _ d: PictureDecoder) {
        switch m {
        case let .videoConfig(c): d.reset(c)
        case let .videoFrame(_, _, key, _, sharp, rects, data): d.decode(data, sharp: sharp, rects: key ? nil : rects, FrameArrival(capturedUs: nil, receivedUs: 0))
        default: break
        }
    }

    private func decoder(_ screen: Screen) -> PictureDecoder {
        let d = PictureDecoder(sharp: true, hardwareOnly: false)
        d.onFrame = { pb, _, _ in screen.show(pb) }
        d.onError = { screen.failed("base: \($0)") }
        d.onSharpError = { screen.failed("sharp: \($0)\($1 ? ", giving up" : "")") }
        return d
    }

    @Test(.enabled(if: decodes444 && hasMetal)) func aHybridSessionIsShownBitForBit() async throws {
        let r = try Recording(), screen = Screen(), d = decoder(screen)
        #expect(r.messages.count == r.screens.count)
        for (i, m) in r.messages.enumerated() {
            let before = screen.count
            feed(m, d)
            guard let want = r.screens[i] else { continue }
            if case let .videoFrame(_, _, _, _, _, rects, _) = m, rects == [] {
                try await Task.sleep(for: .milliseconds(300))
                #expect(screen.count == before, "a frame that changes nothing isn't shown")
            } else {
                #expect(await screen.wait { $0.count > before }, "message \(i)")
            }
            #expect(screen.picture.map { Recording.matches($0, want) } == true, "message \(i): \(want.chroma)")
        }
        #expect(screen.errors == [])
        d.invalidate()
    }

    @Test(.enabled(if: decodes444 && hasMetal)) func framesAllAtOnceEndTheSame() async throws {
        let r = try Recording(), slow = Screen(), one = decoder(slow)
        var fed = 0, exact = true
        // Up to each frame, everything sent in one go, as after a network stall.
        for end in Array(3 ... 12) + [r.messages.count] {
            // What it has to look like: one frame after the other.
            for i in fed ..< end {
                feed(r.messages[i], one)
                if let s = r.screens[i] { exact = await slow.wait { $0.picture.map { Recording.matches($0, s) } == true } && exact }
            }
            fed = end
            #expect(exact, "one by one, up to message \(end)")
            let want = planes(slow.picture!)
            let screen = Screen(), d = decoder(screen)
            for m in r.messages[..<end] { feed(m, d) }
            // A patch may come from a later base picture than the one that brought it, with the same
            // content encoded once more: nearly the same numbers, not always the very same.
            #expect(await screen.wait { s in
                guard let got = s.picture.map(planes), got.map(\.count) == want.map(\.count) else { return false }
                return zip(got, want).allSatisfy { a, b in zip(a, b).allSatisfy { abs(Int($0) - Int($1)) <= 24 } && zip(a, b).filter { $0 != $1 }.count * 50 < a.count }
            }, "the first \(end) messages")
            #expect(screen.errors == [])
            d.invalidate()
        }
        one.invalidate()
    }

    @Test(.enabled(if: decodes444 && hasMetal)) func aBrokenSharpLayerLeavesTheFastOne() async throws {
        let r = try Recording(), screen = Screen(), d = decoder(screen)
        for m in r.messages[..<4] { feed(m, d) }
        #expect(await screen.wait { $0.count == 2 })
        // One by one: a sharp picture that a newer one overtook isn't decoded at all.
        for n in 1 ... 3 {
            d.decode(Data([0, 0, 0, 1, 0x26, 1, 2, 3, 4, 5, 6, 7]), sharp: true, rects: nil, FrameArrival(capturedUs: nil, receivedUs: 0))
            #expect(await screen.wait { $0.errors.count == n }, "\(screen.errors)")
        }
        #expect(screen.errors.allSatisfy { $0.hasPrefix("sharp: ") })
        #expect(screen.errors.filter { $0.hasSuffix(", giving up") }.count == 1 && screen.errors.last?.hasSuffix(", giving up") == true)
        #expect(screen.picture.map { Recording.matches($0, r.screens[3]!) } == true)
        #expect(!d.showsSharp)
        // The base layer goes on, and so does a sharp layer that recovers.
        for m in r.messages[4 ..< 6] { feed(m, d) }
        #expect(await screen.wait { $0.picture.map { Recording.matches($0, r.screens[5]!) } == true })
        d.invalidate()
    }

    /// The shader's result is the one of whole-number arithmetic on the processor, on every pixel.
    @Test(.enabled(if: hasMetal), arguments: [(640, 384), (1366, 768), (34, 18)]) func patchesAreExact(_ w: Int, _ h: Int) async throws {
        var seed: UInt32 = 7
        func noise() -> UInt8 { seed = seed &* 1_664_525 &+ 1_013_904_223; return UInt8(seed >> 24) }
        let under = picture(.yuv444, w, h) { _, _, _ in noise() }, from = picture(.yuv420, w, h) { _, _, _ in noise() }
        let rects = [FrameRect(x: 0, y: 0, w: 16, h: 16), FrameRect(x: 16, y: 0, w: 17, h: 11), FrameRect(x: UInt16(w - 10), y: UInt16(h - 9), w: 400, h: 400),
                     FrameRect(x: 9999, y: 0, w: 16, h: 16)]
        var want = planes(under)
        let soft = planes(from)
        for r in rects {
            for y in Int(r.y) ..< max(Int(r.y), min(Int(r.y) + Int(r.h), h)) {
                for x in Int(r.x) ..< max(Int(r.x), min(Int(r.x) + Int(r.w), w)) {
                    want[0][y * w + x] = soft[0][y * w + x]
                    let near = y / 2, far = min(max(y % 2 == 1 ? near + 1 : near - 1, 0), h / 2 - 1), left = x / 2, right = min((x + 1) / 2, w / 2 - 1)
                    for c in 0 ..< 2 {
                        func at(_ x: Int, _ y: Int) -> Int { Int(soft[1][y * w + x * 2 + c]) }
                        want[1][(y * w + x) * 2 + c] = UInt8((3 * (at(left, near) + at(right, near)) + at(left, far) + at(right, far) + 4) >> 3)
                    }
                }
            }
        }
        let canvas = try #require(SharpCanvas()), screen = Screen()
        // A second patch right behind the first starts from its result.
        let first = try #require(canvas.patch(.init(under), with: from, rects: Array(rects[..<2])) { if let pb = $0 { screen.show(pb) } })
        _ = try #require(canvas.patch(first, with: from, rects: Array(rects[2...])) { if let pb = $0 { screen.show(pb) } })
        #expect(await screen.wait { $0.count == 2 })
        let got = planes(try #require(screen.picture))
        #expect(got[0] == want[0])
        #expect(got[1] == want[1])
        #expect(planes(under)[0] != got[0], "the picture on screen isn't written to")
        // The same without the graphics card, into a copy.
        _ = canvas.patch(.init(under), with: under, rects: []) { if let pb = $0 { screen.show(pb) } }
        #expect(await screen.wait { $0.count == 3 })
        let copy = try #require(screen.picture)
        #expect(planes(copy) == planes(under))
        #expect(SharpCanvas.write(rects, of: from, onto: copy))
        #expect(planes(copy) == want)
    }

    @Test func everyPictureHasTheSameColorTags() {
        var tags: [NSDictionary] = []
        for (chroma, transfer) in [(Chroma.yuv420, kCVImageBufferTransferFunction_ITU_R_709_2), (.yuv444, kCVImageBufferTransferFunction_ITU_R_2020)] {
            let pb = picture(chroma, 64, 64) { _, _, _ in 128 }
            CVBufferSetAttachment(pb, kCVImageBufferTransferFunctionKey, transfer, .shouldPropagate)
            if chroma == .yuv444 { CVBufferSetAttachment(pb, kCVImageBufferCGColorSpaceKey, CGColorSpace(name: CGColorSpace.displayP3)!, .shouldPropagate) }
            PictureColor.tag(pb)
            tags.append(CVBufferCopyAttachments(pb, .shouldPropagate)! as NSDictionary)
        }
        #expect(tags[0] == tags[1])
    }
}
