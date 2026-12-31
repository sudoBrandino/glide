import GlideCore

extension SessionStats {
    /// Asynchronous decodes can overlap. Suggest a lighter workload without claiming
    /// the viewer dropped frames.
    var viewerOverlayLines: [String] {
        guard let video, maxFps > 0, rates.fps.isFinite,
              let ms = rates.decodeMs, ms.isFinite else { return lines }

        // The requested rate is a ceiling. Allow the longer interval when fewer pictures
        // arrive, and ignore sparse updates (SessionLog treats gaps over 250 ms as still).
        let fps = min(rates.fps, Double(maxFps))
        guard fps >= 4, ms > 1000 / fps else { return lines }

        if fps > 30 {
            return lines + ["Slow decode · Try a lower Frame Rate"]
        }
        if video.width > 1920 && view.w > 1920 {
            return lines + ["Slow decode · Lower Stream Resolution"]
        }
        return lines + ["Slow decode · Try pausing other video"]
    }
}
