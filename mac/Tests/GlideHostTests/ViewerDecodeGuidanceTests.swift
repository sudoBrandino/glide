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
        #expect(s.viewerOverlayLines == s.lines + ["high decode 20.0/16.7 ms per frame · try a lower Frame Rate"])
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
                  stats(fps: .infinity), stats(fps: 2, decodeMs: 600),
                  stats(fps: 8, decodeMs: 200), stats(fps: 19.99, decodeMs: 60)] {
            #expect(s.viewerOverlayLines == s.lines)
        }
    }

    @Test func avoidsSuggestingLimitsThatWouldNotReduceTheStream() {
        var s = stats(fps: 30, decodeMs: 40, maxFps: 30)
        #expect(s.viewerOverlayLines == s.lines + ["high decode 40.0/33.3 ms per frame · lower Stream Resolution"])
        s.view = (1920, 1080)
        #expect(s.viewerOverlayLines == s.lines + ["high decode 40.0/33.3 ms per frame · try pausing other video"])
        s.view = (2560, 1440)
        s.video?.width = 1920
        #expect(s.viewerOverlayLines == s.lines + ["high decode 40.0/33.3 ms per frame · try pausing other video"])
    }

    @Test func suggestsTheLimitThatFitsTheDecodeTime() {
        // 40 ms doesn't fit 30 fps either: a smaller picture first, unless it is small already.
        var s = stats(decodeMs: 40)
        #expect(s.viewerOverlayLines.last == "high decode 40.0/16.7 ms per frame · lower Stream Resolution")
        s.view = (1920, 1080)
        #expect(s.viewerOverlayLines.last == "high decode 40.0/16.7 ms per frame · try a lower Frame Rate")
        // The interval is the measured one: fewer pictures than asked for are further apart.
        #expect(stats(fps: 40, decodeMs: 26).viewerOverlayLines.last == "high decode 26.0/25.0 ms per frame · try a lower Frame Rate")
        #expect(stats(fps: 20, decodeMs: 51).viewerOverlayLines.last == "high decode 51.0/50.0 ms per frame · lower Stream Resolution")
    }
}
