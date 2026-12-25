import CoreMedia
import Foundation
import GlideCore
import os
import VideoToolbox

/// HEVC/H.264 encoder producing Annex-B access units, on the graphics hardware. Only H.264 may use the
/// processor, where there is no such hardware (a virtual machine).
final class VideoEncoder {
    struct Settings: Equatable {
        var width: Int
        var height: Int
        var codec: Codec
        var chroma: Chroma
        var fps: Int
        var bitrate: Int  // bits/s
        /// Low-latency rate control (4:2:0 only); nil = the default (`GLIDE_LL`).
        var lowLatencyRC: Bool? = nil
        /// H.264 without the graphics hardware, for tests and measuring.
        var onProcessor = false
        /// Another profile than the usual one, for measuring.
        var profile: String? = nil
    }

    enum Result {
        /// An access unit (Annex-B, parameter sets prepended on keyframes).
        case frame(Data, keyframe: Bool)
        /// Nothing entered the reference chain: VideoToolbox dropped the frame (real-time mode),
        /// the submit failed (the next frame is forced to a keyframe already), or the session is
        /// invalidated. The next frame can follow normally.
        case dropped
        /// The frame may have been encoded but can't be delivered (encoder error, data not ready,
        /// malformed output): the encoder's reference chain is now ahead of the viewer, so the
        /// caller must request a keyframe.
        case lost
        /// The compression session is gone (kVTInvalidSessionErr, e.g. after sleep/wake, or
        /// a malfunction): every later encode fails too, so rebuild the encoder now.
        case sessionInvalid

        var data: Data? { if case let .frame(d, _) = self { return d }; return nil }
        var isSessionInvalid: Bool { if case .sessionInvalid = self { return true }; return false }
    }

    /// Called exactly once per `encode` call, on a VideoToolbox thread (or synchronously from
    /// `encode` when the frame could not be submitted). Callers that count frames in flight must
    /// treat every result as completion.
    typealias Output = (_ result: Result, _ pts: CMTime, _ encodeMs: Double) -> Void

    let settings: Settings
    private var session: VTCompressionSession?
    /// Per-frame failures can repeat at the frame rate: log the first few, then every 100th.
    private let failLog = RateLimitedLog(first: 5, every: 100)
    private let forceKey = OSAllocatedUnfairLock(initialState: true)
    /// The graphics hardware encodes, not the processor.
    let hardware: Bool
    /// For an encoder that may keep pictures until later ones arrive. The processor's one keeps nine
    /// to thirteen, more than `VideoPipeline` ever hands in: nothing would come out. So each picture is asked for
    /// right away, which waits until it is encoded: on this queue, never on the caller's.
    private let own: DispatchQueue?
    /// Hand in the next picture when this one is out. More would only wait here and get old.
    var oneAtATime: Bool { own != nil }

    init(_ s: Settings) throws {
        settings = s
        // Low-latency RC measured worse on real 4K desktop content (22 vs 18.5 ms, and ~6x fewer bits per
        // frame -> visibly softer), and ~100 ms with 4:4:4. Default to normal RC; GLIDE_LL=1 opts in.
        let lowLatency = s.chroma == .yuv420 && (s.lowLatencyRC ?? (ProcessInfo.processInfo.environment["GLIDE_LL"] == "1"))
        let key = s.codec == .hevc ? kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder
                                   : kVTVideoEncoderSpecification_EnableHardwareAcceleratedVideoEncoder
        var spec: [CFString: Any] = [key: !s.onProcessor]
        if lowLatency { spec[kVTVideoEncoderSpecification_EnableLowLatencyRateControl] = true }
        var sess: VTCompressionSession?
        let st = VTCompressionSessionCreate(
            allocator: nil, width: Int32(s.width), height: Int32(s.height),
            codecType: s.codec == .hevc ? kCMVideoCodecType_HEVC : kCMVideoCodecType_H264,
            encoderSpecification: spec as CFDictionary, imageBufferAttributes: nil,
            compressedDataAllocator: nil, outputCallback: nil, refcon: nil, compressionSessionOut: &sess)
        guard st == noErr, let sess else { throw NSError(domain: "VideoEncoder", code: Int(st), userInfo: [NSLocalizedDescriptionKey: "VTCompressionSessionCreate failed \(st)"]) }
        session = sess

        let profile: CFString
        switch (s.codec, s.chroma) {
        case (.hevc, .yuv444): profile = "HEVC_Main444_AutoLevel" as CFString
        case (.hevc, _): profile = kVTProfileLevel_HEVC_Main_AutoLevel
        case (.h264, _): profile = kVTProfileLevel_H264_High_AutoLevel
        }
        func set(_ k: CFString, _ v: CFTypeRef) {
            let r = VTSessionSetProperty(sess, key: k, value: v)
            if r != noErr { VideoEncoder.rejected(k, r) }
        }
        set(kVTCompressionPropertyKey_ProfileLevel, s.profile.map { $0 as CFString } ?? profile)
        set(kVTCompressionPropertyKey_RealTime, kCFBooleanTrue)
        set(kVTCompressionPropertyKey_AllowFrameReordering, kCFBooleanFalse)
        set(kVTCompressionPropertyKey_ExpectedFrameRate, s.fps as CFNumber)
        set(kVTCompressionPropertyKey_AverageBitRate, s.bitrate as CFNumber)
        set(kVTCompressionPropertyKey_MaxKeyFrameInterval, (s.fps * 3600) as CFNumber)
        set(kVTCompressionPropertyKey_MaxFrameDelayCount, 0 as CFNumber)
        set(kVTCompressionPropertyKey_PrioritizeEncodingSpeedOverQuality, kCFBooleanTrue)
        set(kVTCompressionPropertyKey_ColorPrimaries, kCVImageBufferColorPrimaries_ITU_R_709_2)
        set(kVTCompressionPropertyKey_TransferFunction, kCVImageBufferTransferFunction_ITU_R_709_2)
        set(kVTCompressionPropertyKey_YCbCrMatrix, kCVImageBufferYCbCrMatrix_ITU_R_709_2)
        VTCompressionSessionPrepareToEncodeFrames(sess)
        // HEVC requires it above, and low-latency rate control exists only there (but doesn't answer).
        hardware = s.codec == .hevc || lowLatency || VideoEncoder.onHardware(sess)
        let queue = DispatchQueue(label: "glide.video.encoder", qos: .userInteractive)
        #if arch(arm64)
        own = hardware ? nil : queue
        #else
        own = queue  // Nobody has tried the graphics hardware of a real Intel Mac yet.
        #endif
    }

    /// Only a clear yes counts: the processor's encoder doesn't know the question (-12900).
    private static func onHardware(_ s: VTCompressionSession) -> Bool {
        var value: Unmanaged<CFTypeRef>?
        let st = VTSessionCopyProperty(s, key: kVTCompressionPropertyKey_UsingHardwareAcceleratedVideoEncoder,
                                       allocator: nil, valueOut: &value)
        let answer = value?.takeRetainedValue() as? Bool
        return st == noErr && answer == true
    }

    deinit { invalidate() }

    func invalidate() {
        guard let s = session else { return }
        session = nil
        // After the picture it is working on, without waiting for that.
        if let own { own.async { VTCompressionSessionInvalidate(s) } } else { VTCompressionSessionInvalidate(s) }
    }

    func requestKeyframe() { forceKey.withLock { $0 = true } }

    /// An encoder that doesn't have a property never has it, and every new size or rate makes a new
    /// encoder: once per property and reason is enough.
    static func rejected(_ key: CFString, _ status: OSStatus) {
        let line = "encoder: property \(key) rejected (\(status))"
        if rejections.withLock({ $0.insert(line).inserted }) { log(line) }
    }
    private static let rejections = OSAllocatedUnfairLock(initialState: Set<String>())

    /// Sets a compression session property after creation (experiments / tuning).
    /// With `oneAtATime`, between two pictures: a refusal is only logged.
    @discardableResult
    func setProperty(_ key: CFString, _ value: CFTypeRef) -> Bool {
        guard let session else { return false }
        if let own {
            own.async {
                let r = VTSessionSetProperty(session, key: key, value: value)
                if r != noErr { Self.rejected(key, r) }
            }
            return true
        }
        let r = VTSessionSetProperty(session, key: key, value: value)
        if r != noErr { Self.rejected(key, r) }
        return r == noErr
    }

    /// Same bitstream and reference chain. The keyframe spacing is a hint (about an hour).
    func updateRate(fps: Int, bitrate: Int) -> Bool {
        guard setProperty(kVTCompressionPropertyKey_ExpectedFrameRate, fps as CFNumber),
              setProperty(kVTCompressionPropertyKey_AverageBitRate, bitrate as CFNumber) else { return false }
        setProperty(kVTCompressionPropertyKey_MaxKeyFrameInterval, (fps * 3600) as CFNumber)
        return true
    }

    var keyframePending: Bool { forceKey.withLock { $0 } }

    /// Statuses after which the session can't encode again.
    static func isSessionFatal(_ st: OSStatus) -> Bool {
        st == kVTInvalidSessionErr || st == kVTVideoEncoderMalfunctionErr || st == kVTSessionMalfunctionErr
    }

    func encode(_ pb: CVPixelBuffer, pts: CMTime, output: @escaping Output) {
        // VideoToolbox may or may not call the handler when EncodeFrame fails synchronously; the
        // guard makes the completion exactly-once either way.
        let once = OnceFlag()
        let complete: Output = { r, pts, ms in if once.claim() { output(r, pts, ms) } }
        guard let session else { complete(.dropped, pts, 0); return }
        let key = forceKey.withLock { k in defer { k = false }; return k }
        let t0 = CACurrentMediaTimeCompat()
        let codec = settings.codec
        let failLog = self.failLog, forceKey = self.forceKey
        /// False: not taken.
        let submit = { () -> Bool in
            let props: CFDictionary? = key ? [kVTEncodeFrameOptionKey_ForceKeyFrame: true] as CFDictionary : nil
            let st = VTCompressionSessionEncodeFrame(session, imageBuffer: pb, presentationTimeStamp: pts, duration: .invalid,
                                                     frameProperties: props, infoFlagsOut: nil) { status, flags, sb in
                let ms = (CACurrentMediaTimeCompat() - t0) * 1000
                if status == noErr && (sb == nil || flags.contains(.frameDropped)) { complete(.dropped, pts, ms); return }
                guard status == noErr, let sb, CMSampleBufferDataIsReady(sb) else {
                    failLog.log("encoder: frame error \(status)\(status == noErr ? " (data not ready)" : "")")
                    complete(VideoEncoder.isSessionFatal(status) ? .sessionInvalid : .lost, pts, ms)
                    return
                }
                if let (data, key) = VideoEncoder.annexB(sb, codec: codec) {
                    complete(.frame(data, keyframe: key), pts, ms)
                } else {
                    failLog.log("encoder: malformed encoder output, dropping the frame")
                    complete(.lost, pts, ms)
                }
            }
            if st != noErr {
                failLog.log("encoder: EncodeFrame failed \(st)")
                forceKey.withLock { $0 = true }
                complete(VideoEncoder.isSessionFatal(st) ? .sessionInvalid : .dropped, pts, (CACurrentMediaTimeCompat() - t0) * 1000)
            }
            return st == noErr
        }
        guard let own else { _ = submit(); return }
        own.async {
            guard submit() else { return }
            // Returns when the picture is encoded.
            let st = VTCompressionSessionCompleteFrames(session, untilPresentationTimeStamp: pts)
            guard st != noErr else { return }
            failLog.log("encoder: CompleteFrames failed \(st)")
            complete(VideoEncoder.isSessionFatal(st) ? .sessionInvalid : .lost, pts, (CACurrentMediaTimeCompat() - t0) * 1000)
        }
    }

    /// Converts a length-prefixed (AVCC/HVCC) sample to Annex-B, prepending parameter sets on keyframes.
    /// Nil for malformed output: NAL lengths that aren't 4 bytes, or a keyframe without parameter
    /// sets (the viewer can't start decoding from it).
    static func annexB(_ sb: CMSampleBuffer, codec: Codec) -> (Data, Bool)? {
        guard let block = CMSampleBufferGetDataBuffer(sb) else { return nil }
        var isKey = true
        if let atts = CMSampleBufferGetSampleAttachmentsArray(sb, createIfNecessary: false) as? [[CFString: Any]],
           let a = atts.first, let notSync = a[kCMSampleAttachmentKey_NotSync] as? Bool {
            isKey = !notSync
        }

        // Collect parameter sets on keyframes so we know the exact output size upfront.
        var paramSets: [(ptr: UnsafePointer<UInt8>, size: Int)] = []
        var paramBytes = 0
        var count = 0
        let fd = CMSampleBufferGetFormatDescription(sb)
        if let fd {
            var nalHeaderLen: Int32 = 0
            let st = codec == .hevc
                ? CMVideoFormatDescriptionGetHEVCParameterSetAtIndex(fd, parameterSetIndex: 0, parameterSetPointerOut: nil, parameterSetSizeOut: nil, parameterSetCountOut: &count, nalUnitHeaderLengthOut: &nalHeaderLen)
                : CMVideoFormatDescriptionGetH264ParameterSetAtIndex(fd, parameterSetIndex: 0, parameterSetPointerOut: nil, parameterSetSizeOut: nil, parameterSetCountOut: &count, nalUnitHeaderLengthOut: &nalHeaderLen)
            // The NAL walk below assumes 4-byte length prefixes. (A failed query leaves `count` 0,
            // which a keyframe rejects below.)
            if st == noErr, nalHeaderLen != 4 { return nil }
        }
        if isKey {
            guard let fd, count > 0 else { return nil }
            paramSets.reserveCapacity(count)
            for i in 0..<count {
                var ptr: UnsafePointer<UInt8>?
                var size = 0
                let st = codec == .hevc
                    ? CMVideoFormatDescriptionGetHEVCParameterSetAtIndex(fd, parameterSetIndex: i, parameterSetPointerOut: &ptr, parameterSetSizeOut: &size, parameterSetCountOut: nil, nalUnitHeaderLengthOut: nil)
                    : CMVideoFormatDescriptionGetH264ParameterSetAtIndex(fd, parameterSetIndex: i, parameterSetPointerOut: &ptr, parameterSetSizeOut: &size, parameterSetCountOut: nil, nalUnitHeaderLengthOut: nil)
                if st == noErr, let ptr {
                    paramSets.append((ptr, size))
                    paramBytes += 4 + size
                }
            }
            guard paramSets.count == count else { return nil }
        }

        @inline(__always)
        func writeStartCode(_ dst: UnsafeMutablePointer<UInt8>) {
            dst[0] = 0; dst[1] = 0; dst[2] = 0; dst[3] = 1
        }

        @inline(__always)
        func writeParamSets(into dst: UnsafeMutablePointer<UInt8>) -> Int {
            var pos = 0
            for ps in paramSets {
                writeStartCode(dst + pos)
                pos += 4
                if ps.size > 0 {
                    memcpy(dst + pos, ps.ptr, ps.size)
                    pos += ps.size
                }
            }
            return pos
        }

        // Fast path: contiguous CMBlockBuffer (the normal VideoToolbox case).
        var atOffset = 0
        var total = 0
        var raw: UnsafeMutablePointer<CChar>?
        if CMBlockBufferGetDataPointer(block, atOffset: 0, lengthAtOffsetOut: &atOffset, totalLengthOut: &total, dataPointerOut: &raw) == noErr,
           let raw, atOffset == total {
            let src = UnsafeRawPointer(raw).assumingMemoryBound(to: UInt8.self)
            // Pass 1: validate 4-byte length-prefixed NALs and compute exact Annex-B byte length.
            var off = 0
            var nalBytes = 0
            while off + 4 <= total {
                let len = Int(UInt32(src[off]) << 24 | UInt32(src[off + 1]) << 16 | UInt32(src[off + 2]) << 8 | UInt32(src[off + 3]))
                off += 4
                guard len > 0, off + len <= total else { return nil }
                nalBytes += 4 + len
                off += len
            }
            let exactLen = paramBytes + nalBytes
            if exactLen == 0 { return (Data(), isKey) }
            guard let buf = malloc(exactLen) else { return nil }
            let dst = buf.assumingMemoryBound(to: UInt8.self)
            var pos = writeParamSets(into: dst)
            // Pass 2: write Annex-B start codes and copy each NAL directly into the exact buffer.
            off = 0
            while off + 4 <= total {
                let len = Int(UInt32(src[off]) << 24 | UInt32(src[off + 1]) << 16 | UInt32(src[off + 2]) << 8 | UInt32(src[off + 3]))
                off += 4
                writeStartCode(dst + pos)
                pos += 4
                memcpy(dst + pos, src + off, len)
                pos += len
                off += len
            }
            return (Data(bytesNoCopy: buf, count: exactLen, deallocator: .free), isKey)
        }

        // Non-contiguous block buffer: copy once directly into the final output buffer and patch
        // the 4-byte length prefixes to 4-byte Annex-B start codes in place.
        let blockLen = CMBlockBufferGetDataLength(block)
        let allocLen = paramBytes + blockLen
        if allocLen == 0 { return (Data(), isKey) }
        guard let buf = malloc(allocLen) else { return nil }
        let dst = buf.assumingMemoryBound(to: UInt8.self)
        let pos = writeParamSets(into: dst)
        if blockLen > 0 {
            guard CMBlockBufferCopyDataBytes(block, atOffset: 0, dataLength: blockLen, destination: dst + pos) == noErr else {
                free(buf)
                return nil
            }
        }
        let nalBase = dst + pos
        var off = 0
        while off + 4 <= blockLen {
            let len = Int(UInt32(nalBase[off]) << 24 | UInt32(nalBase[off + 1]) << 16 | UInt32(nalBase[off + 2]) << 8 | UInt32(nalBase[off + 3]))
            guard len > 0, off + 4 + len <= blockLen else {
                free(buf)
                return nil
            }
            writeStartCode(nalBase + off)
            off += 4 + len
        }
        return (Data(bytesNoCopy: buf, count: pos + off, deallocator: .free), isKey)
    }
}

@inline(__always) func CACurrentMediaTimeCompat() -> Double { Double(clock_gettime_nsec_np(CLOCK_UPTIME_RAW)) / 1e9 }

/// A flag that can be claimed once, from any thread.
final class OnceFlag: @unchecked Sendable {
    private let lock = NSLock()
    private var done = false
    /// True for the first caller only.
    func claim() -> Bool {
        lock.lock(); defer { lock.unlock() }
        if done { return false }
        done = true
        return true
    }
}

/// Logs the first `first` lines, then every `every`-th (with a count), from any thread.
final class RateLimitedLog: @unchecked Sendable {
    private let lock = NSLock()
    private var count = 0
    private let first: Int, every: Int
    init(first: Int, every: Int) { self.first = first; self.every = every }
    func log(_ line: @autoclosure () -> String) {
        let n: Int = lock.withLock { count += 1; return count }
        if n <= first { glide_host.log(line()) } else if n % every == 0 { glide_host.log(line() + " (×\(n) so far)") }
    }
}
