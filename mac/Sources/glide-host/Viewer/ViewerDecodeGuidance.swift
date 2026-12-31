import Foundation
import GlideCore

extension SessionStats {
    /// The overlay's lines, and what to try when decoding takes longer than the pictures are apart. Compares with the
    /// measured rate, not only the one asked for. Decodes can overlap: this doesn't say that pictures were lost.
    var viewerOverlayLines: [String] {
        guard let video, maxFps > 0, rates.fps.isFinite,
              let ms = rates.decodeMs, ms.isFinite else { return lines }

        // Below 20 fps the screen is mostly still, and the time between pictures says nothing about decoding.
        let fps = min(rates.fps, Double(maxFps))
        guard fps >= 20, ms > 1000 / fps else { return lines }

        // Prefer the limit that brings this decode time within reach: 30 fps, else a smaller picture.
        let canShrink = video.width > 1920 && view.w > 1920
        let advice: String
        if fps > 30, ms <= 1000.0 / 30 || !canShrink {
            advice = "try a lower Frame Rate"
        } else if canShrink {
            advice = "lower Stream Resolution"
        } else {
            advice = "try pausing other video"
        }
        return lines + [String(format: "high decode %.1f/%.1f ms per frame · ", ms, 1000 / fps) + advice]
    }
}
