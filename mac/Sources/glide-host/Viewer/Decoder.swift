import CoreMedia
import CoreVideo
import Foundation
import GlideCore
import VideoToolbox

/// VideoToolbox decoder for the host's Annex-B HEVC / H.264 stream (PROTOCOL.md §3: parameter
/// sets in-band on keyframes, 4-byte start codes, no B-frames). Parsing, format updates, and
/// asynchronous decompression submission run on a dedicated serial `decodeQueue` so the network
/// receive queue doesn't wait for VideoToolbox (but see `VideoBacklog`).
final class VideoDecoder: @unchecked Sendable {
    /// Not private for the tests, which make the decoder stand still.
    let decodeQueue = DispatchQueue(label: "glide.viewer.decode", qos: .userInteractive)
    private var session: VTDecompressionSession?
    private var format: CMVideoFormatDescription?
    private var codec: Codec = .hevc
    private var invalidated = false
    // A VT callback can fail while later frames are in flight. Retire all their output
    // immediately, then rebuild on the decode queue at the next random-access frame.
    private let output = OutputEpoch()
    private var sessionEpoch: Int?
    private var awaitingKeyframe = true

    private let chroma: Chroma
    private let hardwareOnly: Bool

    /// `chroma`: what the stream carries, and so the kind of picture that comes out (8 bits, limited
    /// range). `hardwareOnly`: fail rather than let the processor decode.
    init(chroma: Chroma = .yuv420, hardwareOnly: Bool = false) {
        self.chroma = chroma
        self.hardwareOnly = hardwareOnly
    }

    static func pixelFormat(_ c: Chroma) -> OSType {
        c == .yuv444 ? kCVPixelFormatType_444YpCbCr8BiPlanarVideoRange : kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange
    }

    private func retireOutput(_ epoch: Int? = nil) { output.retire(epoch) }

    /// A decoded frame and how long it took to decode in µs (called on a VideoToolbox output thread).
    var onFrame: ((CVPixelBuffer, UInt64, FrameArrival) -> Void)?
    /// A frame couldn't be decoded (or arrived before any parameter sets): ask for a keyframe.
    var onError: ((String) -> Void)?

    func reset(codec: Codec) {
        backlog.reset()
        decodeQueue.async { [weak self] in
            self?.resetOnQueue(codec: codec)
        }
    }

    private let backlog = VideoBacklog()
    /// See `VideoBacklog.mayWait`.
    var mayWait: Bool {
        get { backlog.mayWait }
        set { backlog.mayWait = newValue }
    }

    /// Pictures were left out because the decoder stood still. `onError` has said so already, but the
    /// keyframe hasn't come.
    var needsKeyframe: Bool { backlog.needsKeyframe }

    func decode(_ annexB: Data, keyframe: Bool, _ arrival: FrameArrival) {
        decode(annexB, keyframe: keyframe, wanted: nil) { [weak self] pb, took in
            if let pb { self?.onFrame?(pb, took, arrival) }
        }
    }

    /// `keyframe`: it needs no earlier frame. `done` is called once: with the picture and how long it
    /// took to decode in µs, or with nil when there is none (`onError` has the reason, unless the frame
    /// was no longer `wanted` when its turn came, belonged to an earlier stream, or was left out
    /// because too many wait). On any thread.
    func decode(_ annexB: Data, keyframe: Bool, wanted: (() -> Bool)?, done: @escaping (CVPixelBuffer?, UInt64) -> Void) {
        let backlog = self.backlog
        guard backlog.take(keyframe: keyframe) else { return done(nil, 0) }
        decodeQueue.async { [weak self] in
            defer { if backlog.done() { self?.onError?("too slow, pictures left out") } }
            guard let self, wanted?() ?? true, self.decodeOnQueue(annexB, done) else { return done(nil, 0) }
        }
    }

    func invalidate() {
        backlog.close()
        // Right away, not on the decode queue: the epoch check stops deliveries of frames
        // VideoToolbox is still decompressing. A callback already past the check may still finish
        // its delivery (Session's StreamGate drops it once the stream is closed).
        retireOutput()
        decodeQueue.async { [weak self] in
            guard let self, !self.invalidated else { return }
            self.invalidated = true
            self.onFrame = nil
            self.onError = nil
            if let s = self.session {
                VTDecompressionSessionInvalidate(s)
            }
            self.session = nil
            self.format = nil
        }
    }

    deinit {
        if let s = session { VTDecompressionSessionInvalidate(s) }
    }

    private func resetOnQueue(codec: Codec) {
        guard !invalidated else { return }
        retireOutput()
        awaitingKeyframe = true
        if let s = session {
            VTDecompressionSessionWaitForAsynchronousFrames(s)
            VTDecompressionSessionInvalidate(s)
        }
        session = nil
        format = nil
        self.codec = codec
    }

    /// True: VideoToolbox has the frame, and calls `done`.
    private func decodeOnQueue(_ annexB: Data, _ done: @escaping (CVPixelBuffer?, UInt64) -> Void) -> Bool {
        guard !invalidated else { return false }
        return annexB.withUnsafeBytes { raw -> Bool in
            guard let base = raw.baseAddress?.assumingMemoryBound(to: UInt8.self), raw.count >= 3 else { return false }
            let isHEVC = codec == .hevc
            var paramRanges: [Range<Int>] = []
            var sliceRanges: [Range<Int>] = []
            var totalAvccBytes = 0
            var keyframe = false

            AnnexB.forEachNAL(in: base, count: raw.count) { range in
                let h = base[range.lowerBound]
                let t = isHEVC ? Int((h >> 1) & 0x3F) : Int(h & 0x1F)
                let isParam = isHEVC ? (t == 32 || t == 33 || t == 34) : (t == 7 || t == 8)
                let isSlice = isHEVC ? t < 32 : (1...5).contains(t)
                if isParam {
                    paramRanges.append(range)
                } else if isSlice {
                    if isHEVC ? (16...23).contains(t) : t == 5 { keyframe = true }
                    sliceRanges.append(range)
                    totalAvccBytes += 4 + range.count
                }
            }

            if session != nil && sessionEpoch != output.current {
                resetOnQueue(codec: codec)
            }
            guard !awaitingKeyframe || keyframe else { onError?("awaiting keyframe"); return false }
            if !paramRanges.isEmpty, !updateFormat(base: base, paramRanges: paramRanges) {
                // The old session must not decode slices meant for the new parameter sets.
                resetOnQueue(codec: codec)
                return false
            }
            guard !sliceRanges.isEmpty, totalAvccBytes > 0 else { return false }
            guard let session, let format else { onError?("frame before parameter sets"); return false }

            guard let mem = malloc(totalAvccBytes) else { return false }
            let dst = mem.assumingMemoryBound(to: UInt8.self)
            var off = 0
            for r in sliceRanges {
                let len = r.count
                withUnsafeBytes(of: UInt32(len).bigEndian) { _ = memcpy(dst + off, $0.baseAddress!, 4) }
                off += 4
                memcpy(dst + off, base + r.lowerBound, len)
                off += len
            }

            var block: CMBlockBuffer?
            var st = CMBlockBufferCreateWithMemoryBlock(allocator: nil, memoryBlock: mem, blockLength: totalAvccBytes,
                                                        blockAllocator: kCFAllocatorMalloc, customBlockSource: nil,
                                                        offsetToData: 0, dataLength: totalAvccBytes, flags: 0, blockBufferOut: &block)
            guard st == noErr, let block else { free(mem); onError?("CMBlockBuffer \(st)"); return false }
            var sb: CMSampleBuffer?
            var size = totalAvccBytes
            st = CMSampleBufferCreateReady(allocator: nil, dataBuffer: block, formatDescription: format, sampleCount: 1,
                                           sampleTimingEntryCount: 0, sampleTimingArray: nil,
                                           sampleSizeEntryCount: 1, sampleSizeArray: &size, sampleBufferOut: &sb)
            guard st == noErr, let sb else { onError?("CMSampleBuffer \(st)"); return false }
            awaitingKeyframe = false
            guard let frameEpoch = sessionEpoch else { return false }
            let errHandler = onError
            let submitted = hostTimeMicros()
            st = VTDecompressionSessionDecodeFrame(session, sampleBuffer: sb, flags: [._EnableAsynchronousDecompression], infoFlagsOut: nil) { status, _, img, _, _ in
                guard status == noErr, let img else {
                    self.retireOutput(frameEpoch)
                    errHandler?("decode status \(status)")
                    done(nil, 0)
                    return
                }
                // Checked under the epoch lock, delivered outside it: the handler enqueues into the
                // display layer and must not hold up retireOutput on other threads.
                let took = hostTimeMicros() &- submitted
                if !self.output.deliver(frameEpoch, { done(img, took) }) { done(nil, 0) }
            }
            if st != noErr { retireOutput(frameEpoch); onError?("decode submit \(st)"); return false }
            return true
        }
    }

    /// False if the parameter sets were bad or no session could be made for them.
    private func updateFormat(base: UnsafePointer<UInt8>, paramRanges: [Range<Int>]) -> Bool {
        var fd: CMFormatDescription?
        let ptrs = paramRanges.map { base + $0.lowerBound }
        let sizes = paramRanges.map(\.count)
        let st = codec == .hevc
            ? CMVideoFormatDescriptionCreateFromHEVCParameterSets(allocator: nil, parameterSetCount: paramRanges.count, parameterSetPointers: ptrs,
                                                                  parameterSetSizes: sizes, nalUnitHeaderLength: 4, extensions: nil, formatDescriptionOut: &fd)
            : CMVideoFormatDescriptionCreateFromH264ParameterSets(allocator: nil, parameterSetCount: paramRanges.count, parameterSetPointers: ptrs,
                                                                  parameterSetSizes: sizes, nalUnitHeaderLength: 4, formatDescriptionOut: &fd)
        guard st == noErr, let fd else { onError?("bad parameter sets (\(st))"); return false }
        if let old = format, session != nil, CMFormatDescriptionEqual(fd, otherFormatDescription: old) { return true }
        if let s = session {
            if VTDecompressionSessionCanAcceptFormatDescription(s, formatDescription: fd) {
                format = fd
                return true
            }
            VTDecompressionSessionWaitForAsynchronousFrames(s)
            VTDecompressionSessionInvalidate(s)
        }
        session = nil
        format = fd
        let decoderSpec: [CFString: Any] = [
            kVTVideoDecoderSpecification_EnableHardwareAcceleratedVideoDecoder: true,
            kVTVideoDecoderSpecification_RequireHardwareAcceleratedVideoDecoder: hardwareOnly,
        ]
        let attrs: [CFString: Any] = [
            kCVPixelBufferPixelFormatTypeKey: Self.pixelFormat(chroma),
            kCVPixelBufferMetalCompatibilityKey: true,
            kCVPixelBufferIOSurfacePropertiesKey: [String: Any](),
        ]
        var s: VTDecompressionSession?
        let cst = VTDecompressionSessionCreate(allocator: nil, formatDescription: fd, decoderSpecification: decoderSpec as CFDictionary,
                                               imageBufferAttributes: attrs as CFDictionary, outputCallback: nil, decompressionSessionOut: &s)
        guard cst == noErr, let s else { onError?("VTDecompressionSessionCreate \(cst)"); return false }
        VTSessionSetProperty(s, key: kVTDecompressionPropertyKey_RealTime, value: kCFBooleanTrue)
        session = s
        sessionEpoch = output.current
        return true
    }
}
