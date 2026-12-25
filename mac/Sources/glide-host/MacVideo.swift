import CoreMedia
import CoreVideo
import Foundation
import GlideCore
import VideoToolbox

/// What this Mac encodes and decodes on its graphics hardware. Apple silicon does all of it. An
/// Intel Mac has no encoder for HEVC 4:4:4, some have none for HEVC, and a virtual machine has none.
enum MacVideo {
    struct Encodes: Equatable, Sendable {
        var hevc = true
        /// Full color: `hybrid` and `sharp` mode.
        var hevc444 = true
    }

    /// The first look at it takes a moment on an Intel Mac, which tries.
    static let encodes: Encodes = {
        #if arch(arm64)
        return Encodes()
        #else
        let hevc = tries(.yuv420)
        let e = Encodes(hevc: hevc, hevc444: hevc && tries(.yuv444))
        let what = e.hevc444 ? "HEVC 4:4:4" : (e.hevc ? "HEVC 4:2:0 (no full color)" : "H.264 only")
        log("encoder: this Mac encodes \(what)")
        return e
        #endif
    }()

    /// No graphics hardware for H.264 (a virtual machine).
    static let processorEncodesH264: Bool = {
        let enc = try? VideoEncoder(.init(width: 640, height: 368, codec: .h264, chroma: .yuv420, fps: 30, bitrate: 1_000_000))
        guard let enc, !enc.hardware else { return false }
        log("encoder: the processor encodes on this Mac, so the picture is at most \(CaptureSizeGovernor.processorWidth) px wide")
        return true
    }()

    /// Without it the viewer asks for H.264, which every Mac decodes.
    static let decodesHEVC = VTIsHardwareDecodeSupported(kCMVideoCodecType_HEVC)

    struct Choice: Equatable {
        var codec: Codec
        /// The viewer can have full color.
        var sharp: Bool
    }

    /// For a viewer that decodes `caps`.
    static func choose(caps: CodecCaps, encodes: Encodes) -> Choice {
        // A viewer that names no codec decodes HEVC, and every viewer decodes H.264.
        let decodesHEVC = caps.contains(.hevc420) || caps.intersection(.codecMask).isEmpty
        let codec: Codec = encodes.hevc && decodesHEVC ? .hevc : .h264
        return Choice(codec: codec, sharp: codec == .hevc && encodes.hevc444 && caps.contains(.hevc444))
    }

    /// Encodes one picture. An encoder that can't do 4:4:4 may take the setting and send 4:2:0 all
    /// the same, so the stream has the last word.
    static func tries(_ chroma: Chroma) -> Bool {
        let w = 640, h = 368
        let format = chroma == .yuv444 ? kCVPixelFormatType_32BGRA : kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange
        var pb: CVPixelBuffer?
        CVPixelBufferCreate(nil, w, h, format,
                            [kCVPixelBufferIOSurfacePropertiesKey: [:]] as CFDictionary, &pb)
        let settings = VideoEncoder.Settings(width: w, height: h, codec: .hevc, chroma: chroma, fps: 30, bitrate: 4_000_000)
        guard let pb, let enc = try? VideoEncoder(settings) else { return false }
        defer { enc.invalidate() }
        final class Box: @unchecked Sendable { var data: Data? }
        let box = Box(), done = DispatchSemaphore(value: 0)
        enc.encode(pb, pts: CMTime(value: 1, timescale: 30)) { r, _, _ in box.data = r.data; done.signal() }
        guard done.wait(timeout: .now() + 3) == .success, let data = box.data else { return false }
        guard let profile = AnnexB.hevcProfile(data) else { return false }
        return chroma == .yuv444 ? profile >= 4 : profile < 4
    }
}
