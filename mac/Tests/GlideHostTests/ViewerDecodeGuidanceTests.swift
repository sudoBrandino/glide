import GlideCore
import Testing
@testable import glide_host

@Suite struct ViewerDecodeGuidanceTests {
    private func stats(fps: Double = 60, decodeMs: Double? = 20, maxFps: Int = 60) -> SessionStats {
        var s = SessionStats(computer: "Private name")
        s.video = VideoConfig(width: 2560, height: 1440, codec: .hevc, chroma: .yuv420, scale: 1)
        s.view = (2560, 1440)
        s.rates = SessionRates(fps: fps, decodeMs: decodeMs)
        s.maxFps = maxFps
        return s
    }

    @Test func addsOneShortLineOnlyWhileOverBudget() {
        var s = stats()
        s.rates = SessionRates.between(SessionCounters(timeUs: 1_000_000),
                                       SessionCounters(timeUs: 2_000_000, frames: 60, decodeUs: 1_200_000))
        s.streamBytes = 1234
        s.sound = .muted
        s.keyboardReleased = true
        s.away = .relayed
        #expect(s.viewerOverlayLines == s.lines + ["Slow decode · Try a lower Frame Rate"])
        s.rates.decodeMs = 1000.0 / 60
        #expect(s.viewerOverlayLines == s.lines)
        s.rates.decodeMs = 10
        s.rttMs = 400
        #expect(s.viewerOverlayLines == s.lines)
    }

    @Test func usesTheLongerFrameInterval() {
        // 10 ms is over budget at 120 fps, but fine for 60 fps in either direction.
        let fast = stats(fps: 120, decodeMs: 10, maxFps: 120)
        #expect(fast.viewerOverlayLines.count == fast.lines.count + 1)
        for s in [stats(fps: 60, decodeMs: 10, maxFps: 120), stats(fps: 120, decodeMs: 10, maxFps: 60),
                  stats(fps: 29.97, decodeMs: 33.35)] {
            #expect(s.viewerOverlayLines == s.lines)
        }
    }

    @Test func ignoresDisconnectedMissingInvalidAndSparseSamples() {
        var disconnected = stats()
        disconnected.video = nil
        for s in [disconnected, stats(decodeMs: nil), stats(decodeMs: .nan), stats(decodeMs: .infinity),
                  stats(decodeMs: -1), stats(maxFps: 0), stats(fps: 0), stats(fps: .nan),
                  stats(fps: .infinity), stats(fps: 2, decodeMs: 600)] {
            #expect(s.viewerOverlayLines == s.lines)
        }
    }

    @Test func avoidsSuggestingLimitsThatWouldNotReduceTheStream() {
        var s = stats(fps: 30, decodeMs: 40, maxFps: 30)
        #expect(s.viewerOverlayLines == s.lines + ["Slow decode · Lower Stream Resolution"])
        s.view = (1920, 1080)
        #expect(s.viewerOverlayLines == s.lines + ["Slow decode · Try pausing other video"])
        s.view = (2560, 1440)
        s.video?.width = 1920
        #expect(s.viewerOverlayLines == s.lines + ["Slow decode · Try pausing other video"])
    }
}
