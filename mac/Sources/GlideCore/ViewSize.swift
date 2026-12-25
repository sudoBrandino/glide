import Foundation

/// Bounds on viewer-requested encoder settings. Dimensions are negotiated separately via ViewSize.
public enum SetModeLimits {
    public static func clamp(bitrateKbps: UInt32, maxFps: UInt8, hostFps: Int, currentFps: Int) -> (bitrateKbps: Int, fps: Int) {
        let bitrate = bitrateKbps == 0 ? 0 : min(max(Int(bitrateKbps), 1_000), 250_000)
        let requestedFps = maxFps == 0 ? currentFps : min(max(Int(maxFps), 10), 240)
        return (bitrate, min(max(requestedFps, 1), max(hostFps, 1)))
    }
}

/// Sanity limits for the viewer's view size (ClientHello / ViewSize `view_w` x `view_h`,
/// PROTOCOL.md §3). The host sizes capture, the virtual display and the display-mode policy
/// from it, so a nonsense value (1 x 1 makes a 0 x 0 capture once rounded to even) must never get
/// that far.
public enum ViewSizeLimits {
    public static let minWidth = 320
    public static let minHeight = 200
    /// Above any monitor a viewer can present on 1:1 (the encoder and `--max-width` cap further).
    public static let maxWidth = 16384
    public static let maxHeight = 16384

    /// The size to use for a reported `w` x `h`: nil when the viewer didn't report one (either
    /// dimension 0 means "unknown"), else each dimension clamped to the limits above.
    public static func clamp(_ w: Int, _ h: Int) -> (w: Int, h: Int)? {
        guard w > 0, h > 0 else { return nil }
        return (Swift.min(Swift.max(w, minWidth), maxWidth), Swift.min(Swift.max(h, minHeight), maxHeight))
    }

    /// The encoded (capture) size for a display of `pixelW` x `pixelH` pixels, scaled down to at
    /// most `maxWidth` wide (aspect kept) and rounded down to even. Never smaller than 2 x 2, even
    /// for a degenerate `maxWidth` or display size. H.264 stays within what every decoder takes.
    public static func captureSize(pixelW: Int, pixelH: Int, maxWidth: Int, codec: Codec) -> (w: Int, h: Int) {
        var pw = Swift.max(pixelW, 2), ph = Swift.max(pixelH, 2)
        let limit = Swift.max(maxWidth, minWidth)
        if pw > limit {
            ph = ph * limit / pw
            pw = limit
        }
        if codec == .h264 { (pw, ph) = fitH264(pw, ph) }
        return (Swift.max(pw & ~1, 2), Swift.max(ph & ~1, 2))
    }

    /// The largest H.264 picture: 36864 blocks of 16x16 pixels (level 5.2; 4096x2304). Many graphics
    /// cards decode no larger ones, while HEVC goes further (PROTOCOL.md §3).
    private static let h264MaxBlocks = 36_864

    /// `w` x `h` made smaller in its shape until H.264 decoders take it: 16 pixels less wide at a time.
    private static func fitH264(_ w: Int, _ h: Int) -> (Int, Int) {
        for nw in stride(from: w, to: 15, by: -16) {
            let nh = h * nw / w
            if ((nw + 15) / 16) * ((nh + 15) / 16) <= h264MaxBlocks { return (nw, nh) }
        }
        return (w, h)
    }
}
