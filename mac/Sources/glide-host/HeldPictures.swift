import CoreMedia
import CoreVideo
import Foundation
import VideoToolbox

/// `glide-host --encode-bench --held`: how many pictures each encoder takes before it gives the first
/// one out, and which setting changes that. Offline: no capture, no network.
///
/// A viewer needs 1. The processor's H.264 encoder took 10 on GitHub's virtual Intel Mac and 14 on an
/// M3 Pro, unless each picture is asked for.
func runHeldPictures() -> Never {
    typealias Setting = (key: CFString, value: CFTypeRef)
    let w = 1280, h = 720, most = 16

    var list: CFArray?
    VTCopyVideoEncoderList(nil, &list)
    print("Encoders on this Mac:")
    for e in (list as? [[CFString: Any]]) ?? [] {
        let hardware = e[kVTVideoEncoderList_IsHardwareAccelerated] as? Bool ?? false
        print("  \(e[kVTVideoEncoderList_EncoderID] ?? "?")  \(e[kVTVideoEncoderList_DisplayName] ?? "?")  \(hardware ? "graphics hardware" : "processor")")
    }

    /// Different in every picture, so none can be skipped as unchanged.
    func picture(_ i: Int) -> CVPixelBuffer {
        var pb: CVPixelBuffer?
        CVPixelBufferCreate(nil, w, h, kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
                            [kCVPixelBufferIOSurfacePropertiesKey: [:]] as CFDictionary, &pb)
        CVPixelBufferLockBaseAddress(pb!, [])
        for plane in 0..<2 {
            let base = CVPixelBufferGetBaseAddressOfPlane(pb!, plane)!.assumingMemoryBound(to: UInt8.self)
            let bpr = CVPixelBufferGetBytesPerRowOfPlane(pb!, plane)
            for y in 0..<CVPixelBufferGetHeightOfPlane(pb!, plane) {
                for x in 0..<bpr { base[y * bpr + x] = plane == 0 ? UInt8(32 + ((x / 8 + y / 8 + i * 3) & 127)) : 128 }
            }
        }
        CVPixelBufferUnlockBaseAddress(pb!, [])
        return pb!
    }

    func hardwareInUse(_ s: VTCompressionSession) -> String {
        var value: Unmanaged<CFTypeRef>?
        let st = VTSessionCopyProperty(s, key: kVTCompressionPropertyKey_UsingHardwareAcceleratedVideoEncoder, allocator: nil, valueOut: &value)
        let on = value?.takeRetainedValue() as? Bool
        var id: Unmanaged<CFTypeRef>?
        VTSessionCopyProperty(s, key: kVTCompressionPropertyKey_EncoderID, allocator: nil, valueOut: &id)
        let name = id?.takeRetainedValue() as? String ?? "unnamed"
        return "\(name) (graphics hardware: \(on.map { $0 ? "yes" : "no" } ?? "no answer, \(st)"))"
    }

    func session(_ codec: CMVideoCodecType, hardware: Bool, lowLatency: Bool) -> (VTCompressionSession?, OSStatus) {
        var spec: [CFString: Any] = [kVTVideoEncoderSpecification_EnableHardwareAcceleratedVideoEncoder: hardware]
        if lowLatency { spec[kVTVideoEncoderSpecification_EnableLowLatencyRateControl] = true }
        var s: VTCompressionSession?
        let st = VTCompressionSessionCreate(allocator: nil, width: Int32(w), height: Int32(h), codecType: codec, encoderSpecification: spec as CFDictionary,
                                            imageBufferAttributes: nil, compressedDataAllocator: nil, outputCallback: nil, refcon: nil, compressionSessionOut: &s)
        return (st == noErr ? s : nil, st)
    }

    func run(_ name: String, _ codec: CMVideoCodecType, hardware: Bool, lowLatency: Bool = false, _ sets: [Setting], flush: Bool = false) {
        let (made, st) = session(codec, hardware: hardware, lowLatency: lowLatency)
        guard let s = made else { print("  \(name): no encoder (\(st))"); return }
        var refused: [String] = []
        for (key, value) in sets {
            let r = VTSessionSetProperty(s, key: key, value: value)
            if r != noErr { refused.append("\(key) (\(r))") }
        }
        VTCompressionSessionPrepareToEncodeFrames(s)
        let out = DispatchSemaphore(value: 0)
        var result = "more than \(most)"
        for i in 1...most {
            let pts = CMTime(value: CMTimeValue(i), timescale: 30)
            let e = VTCompressionSessionEncodeFrame(s, imageBuffer: picture(i), presentationTimeStamp: pts, duration: .invalid,
                                                    frameProperties: nil, infoFlagsOut: nil) { _, _, _ in out.signal() }
            if e != noErr { result = "EncodeFrame failed (\(e))"; break }
            if flush { VTCompressionSessionCompleteFrames(s, untilPresentationTimeStamp: pts) }
            if out.wait(timeout: .now() + (i == 1 ? 1 : 0.25)) == .success { result = "\(i)"; break }
        }
        print("  \(name): first picture out after \(result) in, on \(hardwareInUse(s))\(refused.isEmpty ? "" : "; refused: " + refused.joined(separator: ", "))")
        VTCompressionSessionInvalidate(s)
    }

    let yes: CFTypeRef = kCFBooleanTrue, no: CFTypeRef = kCFBooleanFalse
    func common(_ profile: CFString) -> [Setting] {
        [(kVTCompressionPropertyKey_ProfileLevel, profile), (kVTCompressionPropertyKey_RealTime, yes), (kVTCompressionPropertyKey_AllowFrameReordering, no),
         (kVTCompressionPropertyKey_ExpectedFrameRate, 30 as CFNumber), (kVTCompressionPropertyKey_AverageBitRate, 4_000_000 as CFNumber),
         (kVTCompressionPropertyKey_MaxKeyFrameInterval, 108_000 as CFNumber), (kVTCompressionPropertyKey_MaxFrameDelayCount, 0 as CFNumber),
         (kVTCompressionPropertyKey_PrioritizeEncodingSpeedOverQuality, yes)]
    }
    for (title, codec, hardware) in [("H.264, no graphics hardware", kCMVideoCodecType_H264, false), ("H.264, graphics hardware allowed", kCMVideoCodecType_H264, true),
                                     ("HEVC, graphics hardware allowed", kCMVideoCodecType_HEVC, true)] {
        print("\n\(title):")
        let h264 = codec == kCMVideoCodecType_H264
        let glide = common(h264 ? kVTProfileLevel_H264_High_AutoLevel : kVTProfileLevel_HEVC_Main_AutoLevel)
        run("nothing set", codec, hardware: hardware, [])
        run("as Glide sets them", codec, hardware: hardware, glide)
        run("as Glide, asking for each picture", codec, hardware: hardware, glide, flush: true)
        run("as Glide, low-latency rate control", codec, hardware: hardware, lowLatency: true, glide)
        guard !hardware else { continue }
        run("low-latency rate control only", codec, hardware: hardware, lowLatency: true, [])
        run("as Glide, RealTime off", codec, hardware: hardware, glide + [(kVTCompressionPropertyKey_RealTime, no)])
        run("as Glide, no expected frame rate", codec, hardware: hardware, glide.filter { $0.key != kVTCompressionPropertyKey_ExpectedFrameRate })
        run("as Glide, no bitrate", codec, hardware: hardware, glide.filter { $0.key != kVTCompressionPropertyKey_AverageBitRate })
        run("as Glide, no key-frame interval", codec, hardware: hardware, glide.filter { $0.key != kVTCompressionPropertyKey_MaxKeyFrameInterval })
        run("as Glide, Main", codec, hardware: hardware, common(kVTProfileLevel_H264_Main_AutoLevel))
        run("as Glide, Baseline", codec, hardware: hardware, common(kVTProfileLevel_H264_Baseline_AutoLevel))
        run("as Glide, Constrained Baseline", codec, hardware: hardware, common(kVTProfileLevel_H264_ConstrainedBaseline_AutoLevel))
        run("as Glide, CAVLC", codec, hardware: hardware, glide + [(kVTCompressionPropertyKey_H264EntropyMode, kVTH264EntropyMode_CAVLC)])
        for (name, one) in [("RealTime", (kVTCompressionPropertyKey_RealTime, yes)), ("AllowFrameReordering off", (kVTCompressionPropertyKey_AllowFrameReordering, no)),
                            ("MaxFrameDelayCount 0", (kVTCompressionPropertyKey_MaxFrameDelayCount, 0 as CFNumber)),
                            ("MaxFrameDelayCount 1", (kVTCompressionPropertyKey_MaxFrameDelayCount, 1 as CFNumber))] as [(String, Setting)] {
            run("only \(name)", codec, hardware: hardware, [one])
        }
        if let s = session(codec, hardware: hardware, lowLatency: false).0 {
            var known: CFDictionary?
            VTSessionCopySupportedPropertyDictionary(s, supportedPropertyDictionaryOut: &known)
            print("  it knows: \(((known as? [String: Any]) ?? [:]).keys.sorted().joined(separator: ", "))")
            VTCompressionSessionInvalidate(s)
        }
    }
    exit(0)
}
