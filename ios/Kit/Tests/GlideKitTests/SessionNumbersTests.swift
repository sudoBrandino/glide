import GlideCore
import GlideKit
import XCTest

final class SessionNumbersTests: XCTestCase {
    func testNewConnectionsRespectBothTheChoiceAndTheScreen() {
        for hz in [24, 30, 50, 60, 120] {
            XCTAssertEqual(FrameRateLimit.display.request(screen: hz), hz)
            XCTAssertEqual(FrameRateLimit.fps60.request(screen: hz), min(60, hz))
            XCTAssertEqual(FrameRateLimit.fps30.request(screen: hz), min(30, hz))
        }
    }

    func testActualPictureAndRequestCanDiffer() {
        var stats = SessionStats(computer: "Desk")
        stats.video = VideoConfig(width: 1920, height: 1080, codec: .hevc, chroma: .yuv420, scale: 1)
        stats.view = (2560, 1440)
        stats.maxFps = FrameRateLimit.fps60.request(screen: 120)
        stats.rates = SessionRates(fps: 29.9, mbps: 8.5, decodeMs: 2.3)
        stats.rttMs = 41.2
        stats.udp = true
        let numbers = SessionNumbers(stats)
        XCTAssertEqual(numbers.actual, "29.9 fps · 1920×1080")
        XCTAssertEqual(numbers.requested, "Up to 60 fps · 2560×1440")
        XCTAssertEqual(numbers.video, "UDP · 8.5 Mbps · HEVC 4:2:0")
        XCTAssertEqual(numbers.roundTrip, "41.2 ms")
        XCTAssertEqual(numbers.decode, "2.3 ms")
        XCTAssertNil(numbers.route)
    }

    private func activePicture() -> (SessionStats, LinkState) {
        var stats = SessionStats(computer: "Desk")
        stats.video = VideoConfig(width: 1920, height: 1080, codec: .hevc, chroma: .yuv420, scale: 1)
        stats.maxFps = 60
        stats.rates = .between(SessionCounters(), SessionCounters(timeUs: 1_000_000, frames: 20, bytes: 500_000, decodeUs: 400_000))
        var state = LinkState()
        state.phase = .streaming
        state.video = stats.video
        return (stats, state)
    }

    func testDecodeAdviceUsesMeanMillisecondsAndRequestedLimit() throws {
        let (active, state) = activePicture()
        var stats = active
        XCTAssertEqual(SessionNumbers(stats).decode, "20.0 ms")
        let advice = try XCTUnwrap(SessionNumbers.decodeAdvice(for: stats, state: state))
        XCTAssertTrue(advice.contains("60 fps"))
        XCTAssertTrue(advice.contains("Settings → Frame rate → Up to 30 fps"))

        stats.maxFps = 30
        XCTAssertNil(SessionNumbers.decodeAdvice(for: stats, state: state))
        stats.rates.decodeMs = 35
        XCTAssertTrue(try XCTUnwrap(SessionNumbers.decodeAdvice(for: stats, state: state)).contains("lower display resolution"))

        stats.maxFps = 120
        stats.rates.decodeMs = 10
        XCTAssertTrue(try XCTUnwrap(SessionNumbers.decodeAdvice(for: stats, state: state)).contains("Up to 60 fps"))
    }

    func testDecodeAdviceRequiresStrictlyOverBudgetBeforeRounding() {
        let (active, state) = activePicture()
        var stats = active
        let budget = 1000 / Double(stats.maxFps)
        stats.rates.decodeMs = budget
        XCTAssertNil(SessionNumbers.decodeAdvice(for: stats, state: state))
        stats.rates.decodeMs = budget.nextUp
        XCTAssertNotNil(SessionNumbers.decodeAdvice(for: stats, state: state))
    }

    func testDecodeAdviceSkipsSparseIdleAndInvalidSamples() {
        let (active, state) = activePicture()
        var stats = active
        for fps in [-1.0, 0, 1, 5, 19.99, .nan, .infinity] {
            stats.rates.fps = fps
            XCTAssertNil(SessionNumbers.decodeAdvice(for: stats, state: state))
        }
        stats = active
        for mbps in [-1.0, 0, .nan, .infinity] {
            stats.rates.mbps = mbps
            XCTAssertNil(SessionNumbers.decodeAdvice(for: stats, state: state))
        }
        stats = active
        for ms: Double? in [nil, -1, 0, .nan, .infinity] {
            stats.rates.decodeMs = ms
            XCTAssertNil(SessionNumbers.decodeAdvice(for: stats, state: state))
        }
        stats = active
        stats.maxFps = 0
        XCTAssertNil(SessionNumbers.decodeAdvice(for: stats, state: state))
        stats = active
        stats.video = nil
        XCTAssertNil(SessionNumbers.decodeAdvice(for: stats, state: state))
        stats = active
        stats.rates = SessionRates()
        XCTAssertNil(SessionNumbers.decodeAdvice(for: stats, state: state))
    }

    func testDecodeAdviceDoesNotReuseAnOldSample() {
        let (stats, streaming) = activePicture()
        var state = streaming
        for phase in [LinkState.Phase.paused, .idle, .stopped, .connecting] {
            state.phase = phase
            XCTAssertNil(SessionNumbers.decodeAdvice(for: stats, state: state))
        }
        state.phase = .streaming
        state.silence = "Connection unsteady"
        XCTAssertNil(SessionNumbers.decodeAdvice(for: stats, state: state))
        state.silence = nil
        state.noPicture = "Waiting for a picture"
        XCTAssertNil(SessionNumbers.decodeAdvice(for: stats, state: state))
        state.noPicture = nil
        state.video?.width = 1280
        XCTAssertNil(SessionNumbers.decodeAdvice(for: stats, state: state))
    }

    func testDataReceivedUsesDecimalBytesEvenBeforeTheFirstRate() {
        var stats = SessionStats(computer: "Desk")
        stats.video = VideoConfig(width: 800, height: 600, codec: .h264, chroma: .yuv420, scale: 1)
        XCTAssertNil(SessionNumbers(stats).received)
        let cases: [(UInt64, String)] = [(0, "0 bytes"), (999, "999 bytes"), (1_000, "1.0 KB"),
                                         (1_200_000, "1.2 MB"), (5_600_000_000, "5.6 GB"), (1_000_000_000_000, "1.0 TB")]
        for (bytes, text) in cases {
            stats.streamBytes = bytes
            XCTAssertEqual(SessionNumbers(stats).received, text)
        }
    }

    func testDataReceivedGrowsAndStartsOverOnReconnect() throws {
        let host = try MockHost(["--pair", "60", "--pair-confirm", "yes"])
        let c = Client(host)
        XCTAssertTrue(c.pair())
        XCTAssertTrue(until(3) { (c.stats?.streamBytes ?? 0) > 0 })
        let first = try XCTUnwrap(c.stats?.streamBytes)
        XCTAssertTrue(until(3) { (c.stats?.streamBytes ?? 0) > first })
        let before = try XCTUnwrap(c.stats?.streamBytes)

        c.link.reconnect()
        XCTAssertTrue(until(5) { c.phases.filter { $0 == .streaming }.count == 2 })
        XCTAssertTrue(until(3) {
            guard let bytes = c.stats?.streamBytes else { return false }
            return bytes > 0 && bytes < before
        })
    }

    func testTransportDoesNotDetermineTheRoute() {
        var stats = SessionStats(computer: "Desk")
        stats.video = VideoConfig(width: 800, height: 600, codec: .h264, chroma: .yuv420, scale: 1)
        XCTAssertEqual(SessionNumbers(stats).video, "TCP · H.264 4:2:0")
        XCTAssertNil(SessionNumbers(stats).route)
        stats.away = .relayed
        XCTAssertEqual(SessionNumbers(stats).route, "Through the server")
        stats.away = .direct
        XCTAssertEqual(SessionNumbers(stats).route, "Direct")
        stats.udp = true
        XCTAssertEqual(SessionNumbers(stats).video, "UDP · H.264 4:2:0")
        XCTAssertEqual(SessionNumbers(stats).route, "Direct")
    }

    func testUnknownAndIdleAreDifferent() {
        var stats = SessionStats(computer: "Desk")
        let missing = SessionNumbers(stats)
        XCTAssertEqual(missing.actual, "Unknown")
        XCTAssertEqual(missing.requested, "Unknown limit")
        XCTAssertEqual(missing.video, "Unknown")
        XCTAssertEqual(missing.roundTrip, "Unknown")
        XCTAssertEqual(missing.decode, "Unknown")

        stats.video = VideoConfig(width: 800, height: 600, codec: .hevc, chroma: .yuv420, scale: 1)
        XCTAssertEqual(SessionNumbers(stats).actual, "Unknown fps · 800×600")
        stats.rates = .between(SessionCounters(), SessionCounters(timeUs: 1_000_000, bytes: 400))
        stats.rttMs = 0
        let idle = SessionNumbers(stats)
        XCTAssertEqual(idle.actual, "0.0 fps · 800×600")
        XCTAssertEqual(idle.roundTrip, "0.0 ms")
        XCTAssertEqual(idle.decode, "Unknown")
    }
}
