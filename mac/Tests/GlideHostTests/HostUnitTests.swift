import CoreMedia
import CoreVideo
import Foundation
import GlideCore
import Testing
@testable import glide_host

// MARK: Annex-B packing (VideoEncoder.annexB)

@Suite struct AnnexBTests {
    /// A sample buffer whose data is `chunks` (each its own memory block: >1 chunk is non-contiguous).
    static func sample(_ chunks: [[UInt8]], format: CMFormatDescription? = nil, notSync: Bool? = nil) -> CMSampleBuffer {
        var block: CMBlockBuffer?
        CMBlockBufferCreateEmpty(allocator: nil, capacity: 0, flags: 0, blockBufferOut: &block)
        for c in chunks {
            var sub: CMBlockBuffer?
            CMBlockBufferCreateWithMemoryBlock(allocator: nil, memoryBlock: nil, blockLength: c.count, blockAllocator: nil,
                                               customBlockSource: nil, offsetToData: 0, dataLength: c.count, flags: kCMBlockBufferAssureMemoryNowFlag, blockBufferOut: &sub)
            c.withUnsafeBytes { _ = CMBlockBufferReplaceDataBytes(with: $0.baseAddress!, blockBuffer: sub!, offsetIntoDestination: 0, dataLength: c.count) }
            CMBlockBufferAppendBufferReference(block!, targetBBuf: sub!, offsetToData: 0, dataLength: c.count, flags: 0)
        }
        var size = chunks.reduce(0) { $0 + $1.count }
        var sb: CMSampleBuffer?
        CMSampleBufferCreate(allocator: nil, dataBuffer: block, dataReady: true, makeDataReadyCallback: nil, refcon: nil,
                             formatDescription: format, sampleCount: 1, sampleTimingEntryCount: 0, sampleTimingArray: nil,
                             sampleSizeEntryCount: 1, sampleSizeArray: &size, sampleBufferOut: &sb)
        if let notSync, let atts = CMSampleBufferGetSampleAttachmentsArray(sb!, createIfNecessary: true), CFArrayGetCount(atts) > 0 {
            let d = unsafeBitCast(CFArrayGetValueAtIndex(atts, 0), to: CFMutableDictionary.self)
            CFDictionarySetValue(d, Unmanaged.passUnretained(kCMSampleAttachmentKey_NotSync).toOpaque(),
                                 Unmanaged.passUnretained(notSync ? kCFBooleanTrue : kCFBooleanFalse).toOpaque())
        }
        return sb!
    }

    static func avcc(_ nals: [[UInt8]]) -> [UInt8] {
        nals.flatMap { n -> [UInt8] in
            let l = UInt32(n.count)
            return [UInt8(l >> 24), UInt8(l >> 16 & 0xff), UInt8(l >> 8 & 0xff), UInt8(l & 0xff)] + n
        }
    }

    static func annexB(_ nals: [[UInt8]]) -> [UInt8] { nals.flatMap { [0, 0, 0, 1] + $0 } }

    let nals: [[UInt8]] = [[0x26, 0x01, 0xAA, 0xBB, 0xCC], [0x02, 0x01, 0xD0], Array(repeating: 0x7F, count: 300)]

    @Test func contiguous() throws {
        let r = try #require(VideoEncoder.annexB(Self.sample([Self.avcc(nals)], notSync: true), codec: .hevc))
        #expect([UInt8](r.0) == Self.annexB(nals))
        #expect(r.1 == false)
    }

    @Test func nonContiguousMatchesContiguous() throws {
        let bytes = Self.avcc(nals)
        // Split mid-length-prefix and mid-payload.
        let chunks = [Array(bytes[0..<2]), Array(bytes[2..<11]), Array(bytes[11...])]
        let r = try #require(VideoEncoder.annexB(Self.sample(chunks, notSync: true), codec: .hevc))
        #expect([UInt8](r.0) == Self.annexB(nals))
    }

    @Test func trailingBytesIgnored() throws {
        let r = try #require(VideoEncoder.annexB(Self.sample([Self.avcc(nals) + [0, 0]], notSync: true), codec: .hevc))
        #expect([UInt8](r.0) == Self.annexB(nals))
        let r2 = try #require(VideoEncoder.annexB(Self.sample([Self.avcc(nals), [0, 0]], notSync: true), codec: .hevc))
        #expect([UInt8](r2.0) == Self.annexB(nals))
    }

    @Test func malformedLengthRejected() {
        var bad = Self.avcc(nals)
        bad[3] = 0xFF  // first NAL claims 255 bytes
        #expect(VideoEncoder.annexB(Self.sample([Array(bad[0..<20])]), codec: .hevc) == nil)
        #expect(VideoEncoder.annexB(Self.sample([Array(bad[0..<10]), Array(bad[10..<20])]), codec: .hevc) == nil)
        #expect(VideoEncoder.annexB(Self.sample([[0, 0, 0, 0, 0x26]]), codec: .hevc) == nil)  // zero-length NAL
    }

    // A valid H.264 Baseline SPS/PPS pair (320x240).
    static let sps: [UInt8] = [0x67, 0x42, 0xC0, 0x0D, 0xD9, 0x01, 0x41, 0xFB, 0x01, 0x10, 0x00, 0x00, 0x03, 0x00, 0x10, 0x00, 0x00, 0x03, 0x03, 0xC8, 0xF1, 0x42, 0xA4, 0x80]
    static let pps: [UInt8] = [0x68, 0xCB, 0x83, 0xCB, 0x20]

    static func h264Format(nalHeaderLength: Int32 = 4) -> CMFormatDescription? {
        var fd: CMFormatDescription?
        let st = sps.withUnsafeBufferPointer { s in
            pps.withUnsafeBufferPointer { p in
                let ptrs = [s.baseAddress!, p.baseAddress!], sizes = [sps.count, pps.count]
                return CMVideoFormatDescriptionCreateFromH264ParameterSets(allocator: nil, parameterSetCount: 2, parameterSetPointers: ptrs,
                                                                           parameterSetSizes: sizes, nalUnitHeaderLength: nalHeaderLength, formatDescriptionOut: &fd)
            }
        }
        return st == noErr ? fd : nil
    }

    @Test func keyframePrependsParameterSets() throws {
        let sps = Self.sps, pps = Self.pps
        let fd = try #require(Self.h264Format())
        let idr: [[UInt8]] = [[0x65, 0x88, 0x84, 0x00, 0x33]]
        let key = try #require(VideoEncoder.annexB(Self.sample([Self.avcc(idr)], format: fd, notSync: false), codec: .h264))
        #expect(key.1)
        #expect([UInt8](key.0) == Self.annexB([sps, pps] + idr))
        let delta = try #require(VideoEncoder.annexB(Self.sample([Self.avcc(idr)], format: fd, notSync: true), codec: .h264))
        #expect(!delta.1)
        #expect([UInt8](delta.0) == Self.annexB(idr))
        // Non-contiguous keyframe too.
        let bytes = Self.avcc(idr)
        let split = try #require(VideoEncoder.annexB(Self.sample([Array(bytes[0..<3]), Array(bytes[3...])], format: fd, notSync: false), codec: .h264))
        #expect([UInt8](split.0) == Self.annexB([sps, pps] + idr))
    }

    @Test func keyframeWithoutParameterSetsRejected() {
        // The viewer can't start decoding from a keyframe without SPS/PPS: malformed, not a keyframe.
        let idr: [[UInt8]] = [[0x65, 0x88, 0x84, 0x00, 0x33]]
        #expect(VideoEncoder.annexB(Self.sample([Self.avcc(idr)], notSync: false), codec: .h264) == nil)
        #expect(VideoEncoder.annexB(Self.sample([Self.avcc(idr)]), codec: .h264) == nil)  // no NotSync attachment = sync
    }

    @Test func nonFourByteLengthPrefixRejected() throws {
        let fd = try #require(Self.h264Format(nalHeaderLength: 2))
        let idr: [[UInt8]] = [[0x65, 0x88, 0x84, 0x00, 0x33]]
        #expect(VideoEncoder.annexB(Self.sample([Self.avcc(idr)], format: fd, notSync: false), codec: .h264) == nil)
        #expect(VideoEncoder.annexB(Self.sample([Self.avcc(idr)], format: fd, notSync: true), codec: .h264) == nil)
    }

    @Test func sessionFatalStatuses() {
        #expect(VideoEncoder.isSessionFatal(-12903))  // kVTInvalidSessionErr
        #expect(VideoEncoder.isSessionFatal(-12912))  // kVTVideoEncoderMalfunctionErr
        #expect(VideoEncoder.isSessionFatal(-17691))  // kVTSessionMalfunctionErr
        #expect(!VideoEncoder.isSessionFatal(noErr))
        #expect(!VideoEncoder.isSessionFatal(-12902))  // kVTParameterErr: a per-frame failure
    }
}

// MARK: Encoder completion (VideoPipeline counts frames in flight on it)

@Suite struct EncoderCompletionTests {
    final class Calls: @unchecked Sendable {
        let lock = NSLock()
        var results: [VideoEncoder.Result] = []
        func add(_ r: VideoEncoder.Result) { lock.withLock { results.append(r) } }
        var snapshot: [VideoEncoder.Result] { lock.withLock { results } }
    }

    static func pixelBuffer(_ w: Int, _ h: Int) -> CVPixelBuffer {
        var pb: CVPixelBuffer?
        CVPixelBufferCreate(nil, w, h, kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange, [kCVPixelBufferIOSurfacePropertiesKey: [:]] as CFDictionary, &pb)
        return pb!
    }

    @Test func invalidatedEncoderStillCompletesOnce() throws {
        // Needs a hardware encoder (absent on some CI VMs): nothing to test without one.
        guard let enc = try? VideoEncoder(.init(width: 256, height: 256, codec: .hevc, chroma: .yuv420, fps: 30, bitrate: 1_000_000)) else { return }
        enc.invalidate()
        let calls = Calls()
        enc.encode(Self.pixelBuffer(256, 256), pts: CMTime(value: 1, timescale: 30)) { r, _, _ in calls.add(r) }
        #expect(calls.snapshot.count == 1)
        if case .dropped = calls.snapshot.first! {} else { Issue.record("expected .dropped, got \(calls.snapshot)") }
    }

    @Test func encodedFrameCompletesOnceWithData() async throws {
        guard let enc = try? VideoEncoder(.init(width: 256, height: 256, codec: .hevc, chroma: .yuv420, fps: 30, bitrate: 1_000_000)) else { return }
        let calls = Calls()
        enc.encode(Self.pixelBuffer(256, 256), pts: CMTime(value: 1, timescale: 30)) { r, _, _ in calls.add(r) }
        for _ in 0..<1500 where calls.snapshot.isEmpty { try await Task.sleep(nanoseconds: 10_000_000) }  // up to 15 s on a loaded machine
        try await Task.sleep(nanoseconds: 50_000_000)  // a second call would land by now
        enc.invalidate()
        #expect(calls.snapshot.count == 1)
        guard case let .frame(data, key)? = calls.snapshot.first else { Issue.record("expected a frame, got \(calls.snapshot)"); return }
        #expect(!data.isEmpty)
        #expect(key)  // the first frame is forced to a keyframe
    }

    /// Every Mac can be controlled: without graphics hardware for it, the processor encodes H.264.
    @Test(arguments: [false, true]) func everyMacEncodesH264(onProcessor: Bool) async throws {
        let enc = try VideoEncoder(.init(width: 1280, height: 720, codec: .h264, chroma: .yuv420, fps: 30, bitrate: 4_000_000, onProcessor: onProcessor))
        defer { enc.invalidate() }
        print("H.264, asked for \(onProcessor ? "the processor" : "the graphics hardware"): \(enc.hardware ? "graphics hardware" : "processor")")
        #expect(!(onProcessor && enc.hardware))
        #if arch(arm64)
        // Hardware for HEVC is hardware for H.264 too, and must be recognized: it takes two pictures at once.
        let hevc = try? VideoEncoder(.init(width: 1280, height: 720, codec: .hevc, chroma: .yuv420, fps: 30, bitrate: 4_000_000))
        if !onProcessor, hevc != nil { #expect(enc.hardware) }
        #endif
        let calls = Calls()
        for i in 1...10 {
            // For each picture: one limit for all is used up when the machine stands still once, and then nothing waits any more.
            let end = ContinuousClock.now + .seconds(30)
            enc.encode(Self.pixelBuffer(1280, 720), pts: CMTime(value: CMTimeValue(i), timescale: 30)) { r, _, _ in calls.add(r) }
            // No picture waits for the next one. The first one that does ends the test.
            while calls.snapshot.count < i, ContinuousClock.now < end { try await Task.sleep(nanoseconds: 10_000_000) }
            try #require(calls.snapshot.count == i)
        }
        guard case .frame(_, true)? = calls.snapshot.first else { Issue.record("expected a keyframe, got \(calls.snapshot)"); return }
    }

    /// Ending a session doesn't wait for the encoder, and the picture in it still counts once.
    @Test func endingWhileTheProcessorEncodes() async throws {
        let enc = try VideoEncoder(.init(width: 1280, height: 720, codec: .h264, chroma: .yuv420, fps: 30, bitrate: 4_000_000, onProcessor: true))
        let calls = Calls()
        enc.encode(Self.pixelBuffer(1280, 720), pts: CMTime(value: 1, timescale: 30)) { r, _, _ in calls.add(r) }
        enc.invalidate()
        enc.encode(Self.pixelBuffer(1280, 720), pts: CMTime(value: 2, timescale: 30)) { r, _, _ in calls.add(r) }
        let end = ContinuousClock.now + .seconds(15)
        while calls.snapshot.count < 2, ContinuousClock.now < end { try await Task.sleep(nanoseconds: 10_000_000) }
        try await Task.sleep(nanoseconds: 50_000_000)
        #expect(calls.snapshot.count == 2)
    }

    @Test func hostSendsWhatTheMacEncodes() {
        let all: CodecCaps = [.hevc420, .hevc444, .h264], intel = MacVideo.Encodes(hevc: true, hevc444: false), none = MacVideo.Encodes(hevc: false, hevc444: false)
        #expect(MacVideo.choose(caps: all, encodes: .init()) == MacVideo.Choice(codec: .hevc, sharp: true))
        #expect(MacVideo.choose(caps: all, encodes: intel) == MacVideo.Choice(codec: .hevc, sharp: false), "Fast mode")
        #expect(MacVideo.choose(caps: all, encodes: none) == MacVideo.Choice(codec: .h264, sharp: false))
        #expect(MacVideo.choose(caps: [.hevc420, .h264], encodes: .init()) == MacVideo.Choice(codec: .hevc, sharp: false))
        #expect(MacVideo.choose(caps: [.h264], encodes: .init()) == MacVideo.Choice(codec: .h264, sharp: false))
        #expect(MacVideo.choose(caps: [.clipboard], encodes: .init()) == MacVideo.Choice(codec: .hevc, sharp: false), "a viewer that names no codec")
        // What it finds out agrees with what the encoders do.
        #expect(MacVideo.encodes.hevc || !MacVideo.encodes.hevc444)
        #if !arch(arm64)
        #expect(MacVideo.encodes.hevc == MacVideo.tries(.yuv420))
        #endif
    }

    @Test func onceFlag() {
        let f = OnceFlag()
        #expect(f.claim())
        #expect(!f.claim())
    }
}

// MARK: Cursor shape hashing

@Suite struct CursorHashTests {
    @Test func unpremultipliesAndHashesDeterministically() {
        // BGRA premultiplied: half-transparent mid gray, opaque, fully transparent.
        var a = Data([64, 64, 64, 128, 10, 20, 30, 255, 0, 0, 0, 0])
        var b = a
        let ha = CursorMonitor.unpremultiplyAndHash(&a, w: 3, h: 1, hotKeyX: 100, hotKeyY: 200)
        let hb = CursorMonitor.unpremultiplyAndHash(&b, w: 3, h: 1, hotKeyX: 100, hotKeyY: 200)
        #expect(ha == hb)
        #expect([UInt8](a) == [127, 127, 127, 128, 10, 20, 30, 255, 0, 0, 0, 0])
    }

    @Test func geometryAndPixelsChangeTheHash() {
        let px = Data([64, 64, 64, 128, 10, 20, 30, 255])
        func h(_ d: Data, _ w: Int, _ hh: Int, _ x: Int, _ y: Int) -> UInt64 { var c = d; return CursorMonitor.unpremultiplyAndHash(&c, w: w, h: hh, hotKeyX: x, hotKeyY: y) }
        let base = h(px, 2, 1, 0, 0)
        #expect(base != h(px, 1, 2, 0, 0))
        #expect(base != h(px, 2, 1, 1, 0))
        #expect(base != h(px, 2, 1, 0, 1))
        var other = px; other[4] ^= 1
        #expect(base != h(other, 2, 1, 0, 0))
    }
}

// MARK: Dialer backoff

@Suite struct DialBackoffTests {
    @Test func connectBackoffStaysFastThenCaps() {
        let delays = (1...10).map { Server.connectBackoffDelay(failures: $0) }
        #expect(delays == [2, 2, 2, 4, 6, 8, 10, 10, 10, 10])
    }
}

// MARK: Log isolation

@Suite struct HostLogLocationTests {
    /// With $GLIDE_HOST_CONFIG_DIR set (tests, a second instance) the standard log lives in that
    /// folder: never the installed host's ~/Library/Logs/glide-host.log.
    @Test func configDirKeepsTheLogOutOfLibraryLogs() {
        let dir = FileManager.default.temporaryDirectory.appendingPathComponent("glide-host-tests-\(getpid())").path
        setenv("GLIDE_HOST_CONFIG_DIR", dir, 1)  // the same value SessionBusyTests uses
        #expect(HostLog.standardURL.path == URL(fileURLWithPath: dir, isDirectory: true).appendingPathComponent("glide-host.log").path)
        #expect(!HostLog.standardURL.path.contains("/Library/Logs/"))
    }
}

// MARK: Exit steps (Shutdown.swift)

@Suite(.serialized) @MainActor struct ShutdownTests {
    /// Records the steps instead of touching the real control socket, displays or cloud.
    final class Recorder { var calls: [String] = [] }

    func withRecorder(testMode: Bool, _ body: (Recorder) -> Void) {
        let rec = Recorder()
        let saved = (HostShutdown.steps, HostShutdown.testMode)
        HostShutdown.steps = .init(armBackstop: { rec.calls.append("backstop") },
                                   unlinkSocket: { rec.calls.append("socket") },
                                   restoreDisplays: { rec.calls.append("displays \($0)") },
                                   endManaged: { rec.calls.append("managed") },
                                   releaseInput: { rec.calls.append("input") },
                                   removeSecrets: { rec.calls.append("secrets") },
                                   showScreens: { rec.calls.append("screens") },
                                   endFiles: { rec.calls.append("files") },
                                   stopListening: { rec.calls.append("listener") })
        HostShutdown.testMode = testMode
        HostShutdown.reset()
        defer { (HostShutdown.steps, HostShutdown.testMode) = saved; HostShutdown.reset() }
        body(rec)
    }

    @Test func everyExitRunsTheSameStepsOnceInOrder() {
        withRecorder(testMode: false) { rec in
            HostShutdown.prepare(reason: "SIGTERM")
            // A second exit path (e.g. Quit until next login, then launchd's SIGTERM) adds nothing.
            HostShutdown.prepare(reason: "quit")
            #expect(rec.calls == ["backstop", "screens", "input", "listener", "socket", "secrets", "files", "displays SIGTERM", "managed"])
        }
    }

    @Test func testModeStillClearsSecretsAfterRemovingTheSocket() {
        withRecorder(testMode: true) { rec in
            HostShutdown.prepare(reason: "SIGINT")
            #expect(rec.calls == ["backstop", "screens", "input", "listener", "socket", "secrets"])
        }
    }
}

// MARK: Releasing held input (InputInjector.swift)

@Suite struct InputReleaseTests {
    @Test func ordinaryKeysAreReleasedBeforeModifiers() {
        // a 0x00, Cmd 0x37, Shift 0x38, Caps Lock 0x39, Right Option 0x3D, Return 0x24, F 0x03
        let held: Set<UInt16> = [0x37, 0x00, 0x39, 0x3D, 0x24, 0x38, 0x03]
        #expect(InputInjector.releaseOrder(held) == [0x00, 0x03, 0x24, 0x37, 0x38, 0x39, 0x3D])
        #expect(InputInjector.releaseOrder([]) == [])
        #expect(InputInjector.releaseOrder([0x3B]) == [0x3B])
    }

    /// Shutdown called from an input queue releases that injector inline instead of waiting on
    /// its own queue. A fresh injector holds nothing, so this posts no events.
    @Test func releaseEverywhereFromAnInputQueueDoesNotDeadlock() {
        let injector = InputInjector()
        let start = Date()
        let finished = injector.queue.sync { InputInjector.releaseEverywhere(timeout: 2) }
        #expect(finished)
        #expect(Date().timeIntervalSince(start) < 1.5)
    }
}

// MARK: Trust store persistence (Trust.swift)

@Suite(.serialized) struct TrustStorePersistenceTests {
    init() {
        setenv("GLIDE_HOST_CONFIG_DIR", FileManager.default.temporaryDirectory.appendingPathComponent("glide-host-tests-\(getpid())").path, 1)
        try? FileManager.default.createDirectory(at: HostConfig.dir, withIntermediateDirectories: true)
    }

    /// A pairing that can't be written to host.json changes nothing in memory either, and an
    /// unpair that can't be written still revokes in memory but is reported as an error: the
    /// host never reports "paired"/"removed" for a change a restart would undo, and never
    /// leaves a revoked viewer able to connect.
    @Test func failedSaveChangesNothing() throws {
        let url = HostConfig.url
        let saved = try? Data(contentsOf: url)
        defer {
            if let saved { try? saved.write(to: url) } else { try? FileManager.default.removeItem(at: url) }
        }
        let key = Data(repeating: 7, count: 32)
        let store = TrustStore()
        let kept = PairedViewer(name: "kept", key: Data(repeating: 9, count: 32), paired: Date())
        store.load(HostConfig(pairedViewers: [kept]))
        try Data("{ not json".utf8).write(to: url)  // unreadable: every save refuses
        #expect(throws: (any Error).self) { try store.add(name: "new", key: key) }
        #expect(!store.isPaired(key), "a failed save doesn't pair")
        do {
            try store.remove(matching: "kept")
            Issue.record("a failed unpair save must throw")
        } catch let e as TrustStore.NotSaved {
            #expect(e.removed == [kept])
        }
        #expect(store.list.isEmpty, "a failed unpair save still revokes in memory (fails closed)")
        try FileManager.default.removeItem(at: url)
        try store.add(name: "new", key: key)
        #expect(store.isPaired(key))
        #expect(HostConfig.load().pairedViewers?.contains { $0.keyData == key } == true, "saved")
        #expect(try store.remove(matching: key.hex.uppercased().prefix(12).description).count == 1, "key prefixes match case-insensitively")
        #expect(!store.isPaired(key) && HostConfig.load().pairedViewers?.contains { $0.keyData == key } == false)
    }
}
