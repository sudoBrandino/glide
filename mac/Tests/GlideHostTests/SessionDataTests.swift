import GlideCore
import Testing

@Suite struct SessionDataTests {
    @Test func streamTotalDoesNotDependOnTheSamplingClock() {
        let meter = SessionMeter()
        meter.received(bytes: 1_000_000)
        let first = meter.sample(at: 1_000_000)
        meter.received(bytes: 250_000)
        for time in [first.timeUs, 0, 2_000_000] {
            let sample = meter.sample(at: time)
            #expect(sample.bytes == 1_250_000)
            #expect(meter.receivedBytes == sample.bytes)
        }
        let reconnected = SessionMeter()
        #expect(reconnected.receivedBytes == 0)
        reconnected.received(bytes: 123)
        #expect(reconnected.receivedBytes == 123)
        #expect(meter.receivedBytes == 1_250_000)
    }

    @Test func onlyTheConnectedDesktopHeadingChanges() {
        var stats = SessionStats(computer: "PC")
        stats.video = VideoConfig(width: 1920, height: 1080, codec: .hevc, chroma: .yuv420, scale: 1)
        stats.keyboardReleased = true
        stats.sound = .muted
        let original = stats.lines
        #expect(original[0] == "Glide · PC")
        let cases: [(UInt64, String)] = [(0, "0 bytes"), (1_000, "1.0 KB"), (1_200_000, "1.2 MB"),
                                         (5_600_000_000, "5.6 GB"), (.max, "18446744 TB")]
        for (bytes, text) in cases {
            stats.streamBytes = bytes
            #expect(stats.lines[0] == "Glide · PC · Stream received \(text)")
            #expect(stats.lines.dropFirst() == original.dropFirst())
        }
        stats.video = nil
        #expect(stats.lines == ["Glide · PC", "not connected"])
    }
}
