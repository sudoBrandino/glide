import Foundation
@testable import GlideCore
import Testing

/// The log's lines about a session, and decoding for a hidden window.
@Suite struct SessionLogTests {
    static let ms: UInt64 = 1000, second: UInt64 = 1_000_000

    @Test func percentilesAreWithinTwoPercent() throws {
        var h = DelayHistogram()
        #expect(h.percentile(50) == nil)
        for v in 1...10_000 as ClosedRange<UInt64> { h.add(v * 10) }
        for p in [1.0, 50, 95, 100] { #expect(abs(try #require(h.percentile(p)) / (p * 1000) - 1) < 0.02) }
        var one = DelayHistogram()
        for v in [0, 7, 31] as [UInt64] { one.add(v) }
        #expect(one.percentile(100) == 31, "exact below 32 µs")
        one.add(.max)  // an absurd capture time lands in the last bucket
        #expect(try #require(one.percentile(100)) > 60e6)
        h.merge(one)
        #expect(h.n == 10_004)
    }

    @Test func clocks() {
        var c = ClockOffset()
        #expect(c.local(5) == nil)
        // The other computer is 1 s ahead; the slow exchange doesn't count.
        c.pong(clientUs: 1000, hostUs: 1_001_500, nowUs: 2000)
        c.pong(clientUs: 10_000, hostUs: 1_090_000, nowUs: 90_000)
        #expect(c.local(1_005_000) == 5000)
        c.pong(clientUs: 10, hostUs: 0, nowUs: 5)
        c.pong(clientUs: 0, hostUs: .max, nowUs: 0)  // nonsense doesn't crash
        _ = c.local(.max)
    }

    /// `n` frames, 12 ms to arrive, 0.2 queued, 3 to decode.
    static func play(_ l: SessionLog, from: UInt64, _ n: UInt64, fps: UInt64) {
        for i in 0..<n {
            let r = from + i * second / fps
            let a = l.received(captureUs: r - 12 * ms, refresh: false, nowUs: r)
            l.shown(a, decodeUs: 3 * ms, atUs: r + 3200)
        }
    }

    static let video = VideoConfig(width: 2560, height: 1440, codec: .hevc, chroma: .yuv420, scale: 1)

    /// Delays are the middle of a bucket, so 12 ms reads 11.9.
    @Test func linesForAMinuteAndForTheSession() {
        let l = SessionLog(), t0 = 100 * Self.second
        l.start(atUs: t0)
        l.pong(clientUs: t0, hostUs: t0 + 500, nowUs: t0 + 1000)
        func state(_ bytes: UInt64) -> SessionLog.State { .init(bytes: bytes, video: Self.video, rttMs: 1.04, sound: .playing(bufferMs: 40.4, dropouts: 1, silentMs: 290, bridgedMs: 110)) }
        l.videoPath(udp: true, atUs: t0)
        Self.play(l, from: t0, 1200, fps: 120)
        l.keyframeRequested()
        l.udpLost(frames: 2, resyncs: 1)
        #expect(l.periodIfDue(atUs: t0 + 59 * Self.second, state(0)) == nil)
        #expect(l.periodIfDue(atUs: t0 + 60 * Self.second, state(75_000_000)) ==
            "session 1 min 0 s: UDP, 2560x1440 HEVC 4:2:0, 20.0 fps shown of 20.0 received, 120 while moving, 10.0 Mbps; "
            + "delay p50/p95 ms: total 15.2/15.2, pc+net 11.9/11.9, queue 0.2/0.2, decode 3.0/3.0, rtt 1.0; "
            + "UDP frames lost 2, keyframe requests 1 + 1 over UDP, decode errors 0; sound 40 ms, dropouts 1 (0.3 s silent, 0.1 s bridged)")
        l.videoPath(udp: false, atUs: t0 + 60 * Self.second)
        l.decodeFailed()
        let end = t0 + 240 * Self.second
        #expect(l.periodIfDue(atUs: t0 + 120 * Self.second, .init(bytes: 75_000_000, video: nil, rttMs: nil, sound: nil)) ==
            "session 1 min 0 s: TCP, no video, 0.0 fps shown of 0.0 received, 0.0 Mbps; "
            + "delay p50/p95 ms: total –/–, pc+net –/–, queue –/–, decode –/–, rtt –; "
            + "UDP frames lost 0, keyframe requests 0 + 0 over UDP, decode errors 1; no sound stream")
        #expect(l.total(atUs: end, state(75_000_000)).hasPrefix("session total 4 min 0 s: UDP 25% of the time, 2560x1440 HEVC 4:2:0, 5.0 fps shown of 5.0 received, 120 while moving, 2.5 Mbps; delay p50/p95 ms: total 15.2/15.2,"))
        #expect(l.lasted(atUs: end) == "4 min 0 s")
        #expect(SessionLog.duration(33_000 * Self.second) == "9 h 10 min" && SessionLog.duration(400_000) == "0 s")
    }

    @Test func totalsIncludeEarlierMinutesAndStayWithTheirDisplay() {
        let main = SessionLog(), side = SessionLog()
        let state = SessionLog.State(bytes: 0, video: Self.video, rttMs: nil, sound: nil)
        main.start(atUs: 0)
        Self.play(main, from: Self.second, 3, fps: 60)
        #expect(main.periodIfDue(atUs: 60 * Self.second, state) != nil)
        side.start(atUs: 61 * Self.second)
        Self.play(side, from: 62 * Self.second, 2, fps: 60)
        _ = side.received(captureUs: 0, refresh: false, nowUs: 63 * Self.second)
        #expect(side.total(atUs: 64 * Self.second, state).hasSuffix("frames received 3, shown 2"))
        Self.play(main, from: 65 * Self.second, 1, fps: 60)
        #expect(main.total(atUs: 66 * Self.second, state).hasSuffix("frames received 4, shown 4"))
    }

    @Test func aSingleFrameBeforeAStall() {
        let l = SessionLog()
        let state = SessionLog.State(bytes: 0, video: Self.video, rttMs: nil, sound: nil)
        l.start(atUs: 0)
        #expect(l.total(atUs: Self.second, state).hasSuffix("frames received 0, shown 0"))
        _ = l.received(captureUs: 0, refresh: false, nowUs: 2 * Self.second)
        #expect(l.total(atUs: 120 * Self.second, state).hasSuffix("frames received 1, shown 0"))
    }

    @Test func aRefreshHasNoDelay() {
        let l = SessionLog()
        l.start(atUs: 0)
        l.pong(clientUs: 0, hostUs: 0, nowUs: 0)
        #expect(l.received(captureUs: 5, refresh: true, nowUs: 9_000_000).capturedUs == nil)
        #expect(l.received(captureUs: 5, refresh: false, nowUs: 9).capturedUs == 5)
    }

    /// By reference: `#expect` can't take a call that changes a value.
    final class Window {
        var w: HiddenWindow
        init(visible: Bool) { w = HiddenWindow(visible: visible) }
        var decodes: Bool { w.decodes }
        var waiting: Int? { w.waiting }
        func changed(visible: Bool) -> HiddenWindow.Step { w.changed(visible: visible) }
        func graceOver(_ hiding: Int) -> Bool { w.graceOver(hiding) }
    }

    @Test func goingFullScreenKeepsDecoding() {
        let w = Window(visible: true)
        #expect(w.changed(visible: true) == .none)
        #expect(w.changed(visible: false) == .wait && w.decodes)
        let first = w.waiting
        #expect(w.changed(visible: false) == .none)
        #expect(w.changed(visible: true) == .show && w.decodes)
        // Hidden again: the first wait has nothing to say about it.
        #expect(w.changed(visible: false) == .wait && w.waiting != first)
        #expect(!w.graceOver(first!) && w.decodes)
        let second = w.waiting!
        #expect(w.graceOver(second) && !w.decodes)
        #expect(!w.graceOver(second))
        #expect(w.changed(visible: true) == .resume && w.decodes)
        #expect(HiddenWindow(visible: false).decodes == false)
    }

    @Test func menuCommandsInTheLog() {
        #expect(SessionCommand.sendShortcut(.taskManager).logText == "send Task Manager (Ctrl+Shift+Esc)")
        #expect(SessionCommand.toggleStats.logText == "toggleStats" && SessionCommand.display(2).logText == "display(2)")
    }
}
