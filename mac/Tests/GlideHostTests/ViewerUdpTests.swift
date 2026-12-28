import CryptoKit
import Foundation
@testable import GlideCore
import Testing

/// The viewer's side of a UDP video path (PROTOCOL.md §9). The same cases as the Windows viewer's
/// (windows/src/udp/tests.rs), and then the Mac host's own sender over a link that loses packets.
@Suite struct ViewerUdpTests {
    static let h2c = Data(repeating: 1, count: 32), c2h = Data(repeating: 2, count: 32)
    static let offer = UdpPathMessage.offer(version: 1, port: 7420, connId: 42, maxDatagram: 1200, keyH2C: h2c, keyC2H: c2h)

    static func vectors() throws -> [String: Any] {
        let docs = URL(fileURLWithPath: #filePath).resolvingSymlinksInPath().deletingLastPathComponent().appendingPathComponent("../../../docs/udp-vectors.json")
        return try #require(try JSONSerialization.jsonObject(with: Data(contentsOf: docs)) as? [String: Any])
    }
    static func num(_ v: Any?) -> UInt64? { (v as? NSNumber)?.uint64Value }

    static func part(_ seq: UInt32, _ index: UInt16, _ count: UInt16, flags: UInt8 = 0) -> UdpFragment {
        UdpFragment(flags: flags, epoch: 1, msgSeq: seq, msgLen: UInt32(count), fragIndex: index, fragCount: count, sentUs: 0, data: Data([0]))
    }
    static func frame(_ id: UInt32, key: Bool = false, sharp: Bool = false, _ len: Int = 1) -> Data {
        HostMessage.videoFrame(frameId: id, captureTimeUs: 0, keyframe: key, sharp: sharp, data: Data(repeating: 7, count: len)).encoded
    }
    static func fragments(_ seq: UInt32, _ flags: UInt8, _ msg: Data, epoch: UInt16 = 1) -> [Data] {
        UdpFragment.fragment(msg, fragSize: 1151, flags: flags, epoch: epoch, msgSeq: seq, sentUs: 0)
    }
    static func ranges(_ n: [UdpNack]) -> [[Int]] { n.map { [Int($0.msgSeq), Int($0.first), Int($0.count)] } }

    /// `UdpFrameStream` by reference: `#expect` can't take a call that changes a value.
    final class Frames {
        var s = UdpFrameStream()
        func insert(_ f: UdpFragment, fragSize: Int, now: UInt64, srtt: UInt64?) -> Bool { s.insert(f, fragSize: fragSize, now: now, srtt: srtt) }
        func nacks(_ now: UInt64, srtt: UInt64?) -> [UdpNack] { s.nacks(now, srtt: srtt) }
    }

    /// A receiver that hears what it is told.
    final class Rig {
        let r: UdpVideoReceiver
        init(lastEpoch: UInt16 = 0) { r = UdpVideoReceiver(offer: offer, lastEpoch: lastEpoch, nowUs: 0)! }

        func send(_ n: UInt64, _ payload: Data, _ now: UInt64) {
            r.receive(UdpDatagram.seal(key: SymmetricKey(data: h2c), connId: 42, seq: n, payload: payload), nowUs: now)
            r.tick(nowUs: now)
        }
        @discardableResult
        func path(_ udp: Bool, _ epoch: UInt16, first: UInt32 = 0, at now: UInt64) -> Bool { r.path(udp: udp, epoch: epoch, firstSeq: first, nowUs: now) }

        var ids: [UInt32] {
            r.events.compactMap {
                guard case let .video(d) = $0, case let .videoFrame(id, _, _, _, _, _, _)? = try? HostMessage.decode(d) else { return nil }
                return id
            }
        }
        var reports: [UdpFeedback] {
            r.events.compactMap {
                guard case let .send(d) = $0, let o = UdpDatagram.open(key: SymmetricKey(data: c2h), d),
                      case let .feedback(f)? = try? UdpPayload.decode(o.payload, fragSize: 1151, fromHost: false) else { return nil }
                return f
            }
        }
    }

    @Test func theSharedLossVectors() throws {
        let v = try Self.vectors()
        var checked = 0
        func cases(_ name: String) -> [[String: Any]] { v[name] as? [[String: Any]] ?? [] }
        func arrivals(_ c: [String: Any]) -> [[UInt64]] { (c["arrivals"] as? [[NSNumber]] ?? []).map { $0.map(\.uint64Value) } }
        for c in cases("deadline") {
            #expect(UdpFrameStream.deadline(Self.num(c["srtt_ms"]).map { $0 * 1000 }) == Self.num(c["deadline_ms"])! * 1000)
            checked += 1
        }
        for c in cases("abandon") {
            let srtt = Self.num(c["srtt_ms"]).map { $0 * 1000 }, now = Self.num(c["now_ms"])! * 1000
            var given: [UInt32] = []
            let s = Frames()
            s.s.onAbandon = { given.append($0) }
            for a in arrivals(c) {
                let again: UInt8 = a.count > 4 && a[4] == 1 ? UdpFragment.retransmit : 0
                _ = s.insert(Self.part(UInt32(a[1]), UInt16(a[2]), UInt16(a[3]), flags: again), fragSize: 1, now: a[0] * 1000, srtt: srtt)
                s.s.expire(a[0] * 1000, srtt: srtt)
            }
            s.s.expire(now, srtt: srtt)
            #expect(given == (c["abandoned"] as? [NSNumber])?.map(\.uint32Value), "\(c["name"] ?? "")")
            checked += 1
        }
        for c in cases("nack") {
            let srtt = Self.num(c["srtt_ms"])! * 1000
            let s = Frames()
            for a in arrivals(c) {
                s.s.expire(a[0] * 1000, srtt: srtt)
                _ = s.insert(Self.part(UInt32(a[1]), UInt16(a[2]), UInt16(a[3])), fragSize: 1, now: a[0] * 1000, srtt: srtt)
            }
            #expect(Self.ranges(s.nacks(Self.num(c["now_ms"])! * 1000, srtt: srtt)) == (c["ranges"] as? [[NSNumber]])?.map { $0.map(\.intValue) }, "\(c["name"] ?? "")")
            checked += 1
        }
        #expect(checked == 7 + 16 + 9)
    }

    @Test func missingPiecesAreAskedForAgainAndOnlyThose() {
        var s = Frames()
        for i in stride(from: UInt16(1), to: 140, by: 2) { #expect(s.insert(Self.part(0, i, 140), fragSize: 1, now: 0, srtt: nil)) }
        #expect(s.nacks(2000, srtt: 8000).count == 64)
        #expect(s.nacks(2001, srtt: 8000).count == 6)
        #expect(!s.insert(Self.part(0, 0, 140, flags: UdpFragment.independent), fragSize: 1, now: 3000, srtt: 8000))
        #expect(!s.insert(Self.part(0, 0, 141), fragSize: 1, now: 3000, srtt: 8000))
        #expect(s.insert(Self.part(0, 0, 140, flags: UdpFragment.retransmit), fragSize: 1, now: 3000, srtt: 8000))
        #expect(s.nacks(11999, srtt: 8000).isEmpty)
        let again = Self.ranges(s.nacks(12000, srtt: 8000))
        #expect(again.count == 63 && again[0] == [0, 2, 1])
        #expect(s.nacks(12001, srtt: 8000).count == 6)

        s = Frames()
        #expect(s.insert(Self.part(1, 0, 1), fragSize: 1, now: 0, srtt: nil))
        #expect(Self.ranges(s.nacks(2000, srtt: nil)) == [[0, 0, 65535]])
        #expect(s.insert(Self.part(0, 1, 3), fragSize: 1, now: 3000, srtt: nil))
        #expect(s.nacks(51999, srtt: nil).isEmpty)
        #expect(Self.ranges(s.nacks(52000, srtt: nil)) == [[0, 0, 1], [0, 2, 1]])
    }

    @Test func lossReorderingAndALostKeyframe() throws {
        let rig = Rig(), resync = UdpFragment.resync
        let a = Self.fragments(0, resync, Self.frame(0, key: true, 2500))
        rig.send(0, a[2], 0)
        rig.send(0, a[2], 1)  // replayed
        rig.send(2, a[0], 2)
        #expect(rig.ids.isEmpty)
        rig.path(true, 1, at: 10)
        rig.send(1, Self.fragments(2, 0, Self.frame(2))[0], 500)
        rig.r.tick(nowUs: 2499)
        #expect(Self.ranges(try #require(rig.reports.first).nacks) == [[0, 1, 1]])
        rig.r.tick(nowUs: 4499)
        var fb = try #require(rig.reports.last)
        #expect(Self.ranges(fb.nacks) == [[1, 0, 65535]])
        #expect(fb.highestRx == 2 && fb.rxPackets == 3 && fb.nextSeq == 0 && fb.queueDelayUs == 0)
        var retry = a[1]
        retry[retry.startIndex + 1] |= UdpFragment.retransmit
        rig.send(3, retry, 11000)
        rig.send(4, Self.fragments(1, UdpFragment.retransmit, Self.frame(1))[0], 12000)
        #expect(rig.ids == [0, 1, 2])

        rig.send(5, Self.fragments(3, 0, Self.frame(3, 1500))[0], 13000)
        rig.send(6, Self.fragments(4, 0, Self.frame(4))[0], 14000)
        rig.r.tick(nowUs: 193_999)
        #expect(rig.reports.last?.resyncAfter == .max)
        rig.r.tick(nowUs: 194_000)
        rig.r.tick(nowUs: 195_999)  // at least 2 ms after the last report
        #expect(rig.reports.last?.resyncAfter == 3)
        // Part of the first replacement is lost too, and a sharp keyframe is no replacement.
        rig.send(7, Self.fragments(5, resync, Self.frame(5, key: true, 1500))[1], 196_000)
        rig.send(8, Self.fragments(6, UdpFragment.independent, Self.frame(6, key: true, sharp: true))[0], 197_000)
        rig.send(9, Self.fragments(7, 0, Self.frame(7))[0], 198_000)
        rig.r.tick(nowUs: 376_000)
        #expect(rig.reports.last?.resyncAfter == 5)
        #expect(rig.ids == [0, 1, 2])
        rig.send(10, Self.fragments(8, resync, Self.frame(8, key: true))[0], 444_000)
        rig.send(11, Self.fragments(9, 0, Self.frame(9))[0], 445_000)
        #expect(rig.ids == [0, 1, 2, 8, 9])
        rig.r.tick(nowUs: 455_000)
        fb = try #require(rig.reports.last)
        #expect(fb.nextSeq == 10 && fb.rxPackets == 12 && fb.resyncAfter == .max)
    }

    @Test func skipsIncompleteFramesToCompleteKeyframe() throws {
        let rig = Rig(), resync = UdpFragment.resync
        rig.path(true, 1, at: 10)
        rig.send(0, Self.fragments(0, resync, Self.frame(0, key: true))[0], 100)
        #expect(rig.ids == [0])

        // Missing msg 1 (unseen) and msg 2 (incomplete). Sharp keyframes, P-frames, and incomplete
        // resync keyframes do not trigger a skip.
        rig.send(1, Self.fragments(2, 0, Self.frame(2, 1500))[0], 1000)
        rig.send(2, Self.fragments(3, UdpFragment.independent, Self.frame(3, key: true, sharp: true))[0], 1500)
        rig.send(3, Self.fragments(4, 0, Self.frame(4))[0], 2000)
        let key5 = Self.fragments(5, resync, Self.frame(5, key: true, 1500))
        rig.send(4, key5[0], 2500)
        #expect(rig.ids == [0])

        // Completing msg 5 skips 1...4 immediately without waiting for their deadlines and clears NACKs.
        rig.send(5, key5[1], 3000)
        #expect(rig.ids == [0, 5])
        rig.r.tick(nowUs: 15_000)
        let fb = try #require(rig.reports.last)
        #expect(fb.nextSeq == 6 && fb.resyncAfter == .max && fb.nacks.isEmpty)
    }

    @Test func framesBeforeTheirPathAndASilentHost() {
        var rig = Rig()
        let resync = UdpFragment.resync
        let f = Self.fragments(0, resync, Self.frame(0, key: true, 3))[0]
        rig.send(0, f, 0)
        rig.path(true, 1, at: 1_000_000)
        #expect(rig.ids.isEmpty, "kept for a second")
        rig.send(1, f, 1_000_001)
        rig.r.config()
        rig.send(2, f, 1_000_003)
        rig.send(3, Self.fragments(0, resync, Self.frame(0, key: true, 3), epoch: 2)[0], 1_000_004)
        rig.path(true, 2, at: 1_000_005)
        #expect(rig.ids == [0, 0])
        rig.r.events = []
        rig.r.tick(nowUs: 4_000_005)
        #expect(rig.r.events == [.close(epoch: 2, reason: 1), .path(false)])
        rig.r.events = []
        rig.send(4, UdpPayload.probe(id: 20, sentUs: 1).encoded, 4_000_006)
        #expect(rig.r.events.isEmpty)
        #expect(rig.path(false, 2, at: 4_000_007))

        // No keyframe for 2 s.
        rig = Rig()
        rig.path(true, 1, at: 0)
        rig.send(0, Self.fragments(1, 0, Self.frame(1))[0], 100)
        rig.r.tick(nowUs: 180_100)
        #expect(rig.reports.last?.resyncAfter == 0)
        rig.r.tick(nowUs: 2_180_099)
        #expect(!rig.r.failed)
        rig.r.events = []
        rig.r.tick(nowUs: 2_180_100)
        #expect(rig.r.events == [.close(epoch: 1, reason: 2), .path(false)])
    }

    @Test func pathChanges() {
        for (udp, epoch, first) in [(true, 1, 0), (true, 3, 1), (false, 1, 0)] as [(Bool, UInt16, UInt32)] {
            let rig = Rig(lastEpoch: 1)
            rig.path(true, 2, at: 0)
            rig.r.config()
            rig.r.events = []
            #expect(!rig.path(udp, epoch, first: first, at: 1))
            #expect(rig.r.events == [.close(epoch: 2, reason: 3), .path(false)])
            #expect(rig.path(false, 2, at: 2))
        }
        var rig = Rig(lastEpoch: 2)
        rig.path(true, 2, at: 0)
        #expect(rig.r.events == [.close(epoch: 0, reason: 3)])
        // The host's fallback for a newer epoch crossed the viewer's UdpClose.
        rig = Rig()
        rig.path(true, 1, at: 0)
        rig.r.fail(2)
        rig.r.events = []
        #expect(rig.path(false, 2, at: 1) && rig.r.events.isEmpty)
        // A path that never carried a frame.
        #expect(Rig().path(false, 0, at: 0))
        // Offers this version can't take.
        #expect(UdpVideoReceiver(offer: .offer(version: 2, port: 7420, connId: 42, maxDatagram: 1200, keyH2C: Self.h2c, keyC2H: Self.c2h), lastEpoch: 0, nowUs: 0) == nil)
    }

    @Test func aLostSharpFrameDoesNotStopThePicture() {
        let rig = Rig()
        rig.path(true, 1, at: 0)
        rig.send(0, Self.fragments(0, UdpFragment.resync, Self.frame(1, key: true))[0], 1)
        rig.send(1, Self.fragments(1, UdpFragment.independent, Self.frame(2, sharp: true, 1600))[0], 2)
        rig.send(2, Self.fragments(2, 0, Self.frame(20))[0], 3)
        rig.r.tick(nowUs: 180_003)
        #expect(rig.ids == [1, 20] && rig.reports.last?.resyncAfter == .max)
    }

    @Test func probesReportsAndDelay() throws {
        var rig = Rig()
        for t in stride(from: UInt64(0), through: 3_200_000, by: 10_000) { rig.r.tick(nowUs: t) }
        #expect(rig.r.events.count == 151 && rig.r.events.last == .close(epoch: 0, reason: 1))
        rig = Rig()
        rig.r.tick(nowUs: 0)
        rig.send(0, UdpPayload.probeAck(id: 0, sentUs: 0).encoded, 6000)
        rig.r.tick(nowUs: 20_000)
        rig.send(1, UdpPayload.probeAck(id: 1, sentUs: 20_000).encoded, 42_000)
        rig.send(2, UdpPayload.probeAck(id: 100, sentUs: 0).encoded, 45_000)
        #expect(rig.r.srttUs == 8000)
        rig.path(true, 1, at: 50_000)
        rig.send(3, Self.fragments(0, UdpFragment.independent, Self.frame(0, sharp: true, 1500))[0], 51_000)
        rig.send(4, Self.fragments(1, 0, Self.frame(1))[0], 61_000)
        rig.r.tick(nowUs: 110_999)
        #expect(rig.ids.isEmpty)
        rig.r.tick(nowUs: 111_000)
        #expect(rig.ids == [1])
        let fb = rig.reports[1]
        #expect(fb.queueDelayUs == 10_000 && fb.rxPackets == 5 && fb.rxBytes == 3 * 46 + 1200 + 49 + 15)
        rig.r.tick(nowUs: 2_052_000)
        #expect(try #require(rig.reports.last).queueDelayUs == 0)
    }

    @Test func aStalledMacReadsItsSocketBeforeGivingUp() {
        let rig = Rig()
        rig.path(true, 1, at: 0)
        rig.send(0, Self.fragments(0, UdpFragment.resync, Self.frame(0, key: true))[0], 1)
        let f = Self.fragments(1, 0, Self.frame(1, 1500))
        rig.send(1, f[0], 1000)
        // 300 ms later the rest is still in the socket.
        func hear(_ n: UInt64, _ d: Data, _ now: UInt64) { rig.r.receive(UdpDatagram.seal(key: SymmetricKey(data: Self.h2c), connId: 42, seq: n, payload: d), nowUs: now) }
        rig.r.tickBacklog(nowUs: 300_000)
        hear(2, f[1], 300_100)
        rig.r.tick(nowUs: 300_200)
        #expect(rig.ids == [0, 1])
        // It doesn't wait for a full socket for ever.
        rig.send(3, Self.fragments(2, 0, Self.frame(2, 1500))[0], 301_000)
        rig.r.tickBacklog(nowUs: 700_000)
        #expect(!rig.r.events.contains { if case .loss = $0 { return true }; return false })
        rig.r.tickBacklog(nowUs: 720_000)
        rig.r.reportLoss()
        #expect(rig.r.events.last == .loss(abandoned: 1, resyncs: 1))
        rig.r.reportLoss()
        #expect(rig.r.events.filter { if case .loss = $0 { return true }; return false }.count == 1, "each once")
    }

    @Test func aFloodStaysBounded() {
        var s = Frames()
        _ = s.insert(Self.part(0, 0, 2), fragSize: 1, now: 0, srtt: nil)
        _ = s.insert(Self.part(4_000_000_000, 0, 2), fragSize: 1, now: 1, srtt: nil)
        #expect(s.s.next == 4_000_000_000 - UdpFrameStream.maxAhead && s.s.resyncAfter == s.s.next - 1)
        s = Frames()
        // Each 16 MiB: the fifth pushes the first out.
        for seq in 0..<5 as Range<UInt32> {
            let f = UdpFragment(flags: 0, epoch: 1, msgSeq: seq, msgLen: 16 << 20, fragIndex: 0, fragCount: 14578, sentUs: 0, data: Data(count: 1151))
            #expect(s.insert(f, fragSize: 1151, now: 0, srtt: nil))
        }
        #expect(s.s.next == 1)
    }

    /// The host sends only the first part of a keyframe before it hears from the viewer, which says
    /// nothing before `VideoPath`: late on TCP, that costs no keyframe.
    @Test func aLateVideoPathKeepsTheKeyframe() {
        let parts = Self.fragments(0, UdpFragment.resync, Self.frame(0, key: true, 100_000)), rig = Rig()
        for (i, p) in parts.enumerated() {
            if i == 28 {
                rig.path(true, 1, at: 300_000)
                #expect(rig.ids.isEmpty)
            }
            rig.send(UInt64(i), p, i < 28 ? 1000 : 303_000)
        }
        #expect(rig.ids == [0] && rig.reports.allSatisfy { $0.resyncAfter == UdpVideo.noResync })
    }

    // MARK: The host's sender on the other end

    struct Run { var shown: [UInt32] = [], made: UInt32 = 0, keyframes = 0, skipped = 0, resent = 0, failed = false }

    /// `seconds` of 60 frames a second, losing `loss` in 1000 datagrams each way, each burst
    /// `delay` ms late plus up to `jitter` µs.
    static func session(seconds: UInt64, loss: UInt64, delay: UInt64, jitter: UInt64) -> Run {
        var state: UInt64 = 0x9e37_79b9_7f4a_7c15
        func below(_ n: UInt64) -> UInt64 { state ^= state << 13; state ^= state >> 7; state ^= state << 17; return state % n }
        let home = UdpPeer(raw: Data([1, 2, 3, 4]))
        let s = UdpVideoSender(connId: 42, keyH2C: h2c, keyC2H: c2h, destination: home, ceilingBps: 20_000_000, nowUs: 0)
        let r = UdpVideoReceiver(offer: offer, lastEpoch: 0, nowUs: 0)!
        var wire: [(at: UInt64, toViewer: Bool, d: Data)] = [], run = Run(), started: UInt64?, key = true, now: UInt64 = 0
        while now < seconds * 1_000_000 {
            for w in wire.filter({ $0.at <= now }).sorted(by: { $0.at < $1.at }) {
                if w.toViewer { r.receive(w.d, nowUs: now) } else { _ = s.receive(w.d, from: home, nowUs: now) }
            }
            wire.removeAll { $0.at <= now }
            r.tick(nowUs: now)
            if let t = started, now >= t + UInt64(run.made + UInt32(run.skipped)) * 16_667 {
                if s.backedUp {
                    run.skipped += 1
                } else {
                    let size = key ? 150_000 : 500 + Int(below(UInt64(s.rate.bitrate / 8 / 60)))
                    let m = HostMessage.videoFrame(frameId: run.made, captureTimeUs: 0, keyframe: key, data: Data(repeating: UInt8(run.made & 0xFF), count: size))
                    s.enqueue(m.encoded, resync: key, independent: false, nowUs: now)
                    if key { run.keyframes += 1 }
                    key = false
                    run.made += 1
                }
            }
            let o = s.poll(nowUs: now)
            for e in o.events {
                switch e {
                case .pathUp:
                    s.beginEpoch(1, nowUs: now)
                    _ = r.path(udp: true, epoch: 1, firstSeq: 0, nowUs: now)
                    started = now
                case .resyncNeeded: key = true
                case .bitrate: break
                case .setupFailed, .failed: run.failed = true
                }
            }
            var out = o.datagrams.map { (true, $0.data) }
            for e in r.events {
                switch e {
                case let .send(d): out.append((false, d))
                case let .video(d):
                    guard case let .videoFrame(id, _, _, _, _, _, data)? = try? HostMessage.decode(d) else { run.failed = true; break }
                    if !data.allSatisfy({ $0 == UInt8(id & 0xFF) }) { run.failed = true }
                    run.shown.append(id)
                case .close: run.failed = true
                default: break
                }
            }
            r.events = []
            let at = now + delay * 1000 + below(jitter + 1)
            for (toViewer, d) in out where below(1000) >= loss { wire.append((at, toViewer, d)) }
            now += 500
        }
        run.resent = s.stats.retransmits
        return run
    }

    @Test func everyFrameOfTheRealSenderIsShown() {
        let r = Self.session(seconds: 2, loss: 0, delay: 1, jitter: 0)
        #expect(!r.failed && r.shown.count > 115 && r.shown == Array(0..<UInt32(r.shown.count)) && r.keyframes == 1)
    }

    @Test func lostPacketsAreRepaired() {
        for (loss, delay, jitter) in [(20, 2, 1500), (40, 1, 0), (10, 25, 4000)] as [(UInt64, UInt64, UInt64)] {
            let r = Self.session(seconds: 3, loss: loss, delay: delay, jitter: jitter)
            #expect(!r.failed && r.shown.count + 5 > Int(r.made) && r.skipped == 0, "\(loss): \(r.shown.count) of \(r.made), \(r.skipped) skipped")
            #expect(zip(r.shown, r.shown.dropFirst()).allSatisfy { $0 < $1 }, "in order")
            #expect(r.resent > 0 && r.keyframes <= 2, "\(loss): \(r.resent) resent, \(r.keyframes) keyframes")
        }
    }

    // MARK: Real sockets

    /// The host's end of a session on this computer: offers, sends frames and resends them.
    final class Host: @unchecked Sendable {
        let q = DispatchQueue(label: "test.host")
        let socket: UdpSocket
        var sender: UdpVideoSender?
        let timer: DispatchSourceTimer
        /// What the viewer put on TCP.
        private let lock = NSLock()
        private var said: [UdpPathMessage] = []
        var answers: [UdpPathMessage] { lock.withLock { said } }
        var up = false

        init() throws {
            socket = try UdpSocket(ip: "127.0.0.1", port: 0, queue: q)
            timer = DispatchSource.makeTimerSource(queue: q)
            timer.setEventHandler { [weak self] in self?.poll() }
            timer.schedule(deadline: .now(), repeating: .milliseconds(1))
            timer.activate()
        }
        func hear(_ m: UdpPathMessage) {
            lock.withLock { said.append(m) }
            guard case let .answer(0, port) = m else { return }
            q.async { [self] in
                let s = UdpVideoSender(connId: 42, keyH2C: h2c, keyC2H: c2h, destination: UdpPeer.make(ip: "127.0.0.1", port: port, family: socket.family)!,
                                       ceilingBps: 50_000_000, nowUs: hostTimeMicros())
                sender = s
                socket.register(connId: 42) { d, from in _ = s.receive(d, from: from, nowUs: hostTimeMicros()) }
            }
        }
        func poll() {
            guard let s = sender else { return }
            let o = s.poll(nowUs: hostTimeMicros())
            if o.events.contains(where: { if case .pathUp = $0 { return true }; return false }) { up = true }
            for (d, to) in o.datagrams { socket.send(d, to: to) }
        }
        var offer: UdpPathMessage { .offer(version: 1, port: socket.port, connId: 42, maxDatagram: 1200, keyH2C: h2c, keyC2H: c2h) }
        func end() { q.sync { timer.cancel(); sender = nil; socket.close() } }
    }

    static func wait(_ seconds: Double = 5, _ done: () -> Bool) -> Bool {
        let end = ProcessInfo.processInfo.systemUptime + seconds
        while !done() {
            if ProcessInfo.processInfo.systemUptime > end { return false }
            Thread.sleep(forTimeInterval: 0.005)
        }
        return true
    }

    @Test func aSessionMovesToUdpAndBack() throws {
        let host = try Host(), net = DispatchQueue(label: "test.net")
        defer { host.end() }
        let v = UdpViewer(queue: net) { host.hear($0) }
        var shown: [UInt32] = [], paths: [Bool] = [], bytes = 0
        v.onFrame = { if case let .videoFrame(id, _, _, _, _, _, _)? = try? HostMessage.decode($0) { shown.append(id) } }
        v.onPath = { paths.append($0) }
        v.onReceived = { bytes += $0 }
        func frame(_ id: UInt32, key: Bool, _ size: Int) {
            _ = host.q.sync { host.sender!.enqueue(Self.frame(id, key: key, size), resync: key, independent: false, nowUs: hostTimeMicros()) }
        }
        func shownIds() -> [UInt32] { net.sync { shown } }

        // A VideoPath without a path, then an offer from a computer whose address isn't known.
        net.sync { v.handle(.videoPath(path: 1, epoch: 1, firstSeq: 0), hostIP: "127.0.0.1"); v.handle(host.offer, hostIP: nil) }
        #expect(host.answers == [.close(epoch: 0, reason: 3), .answer(status: 1, port: 0)])

        net.sync { v.handle(host.offer, hostIP: "127.0.0.1") }
        guard case .answer(0, _)? = host.answers.last else { Issue.record("not accepted"); return }
        #expect(Self.wait { host.q.sync { host.up } })
        #expect(net.sync { !v.active && paths.isEmpty })
        // The first frames overtake their VideoPath on TCP.
        _ = host.q.sync { host.sender!.beginEpoch(1, nowUs: hostTimeMicros()) }
        frame(0, key: true, 200_000)
        frame(1, key: false, 5000)
        Thread.sleep(forTimeInterval: 0.05)
        net.sync { v.config(); v.handle(.videoPath(path: 1, epoch: 1, firstSeq: 0), hostIP: "127.0.0.1") }
        for id in 2..<30 as Range<UInt32> { frame(id, key: false, 20_000) }
        #expect(Self.wait { shownIds().count == 30 })
        #expect(shownIds() == Array(0..<30) && net.sync { v.active && paths == [true] && bytes > 700_000 })

        // A new size: a new epoch, after the old one's last frame.
        net.sync { v.config() }
        _ = host.q.sync { host.sender!.beginEpoch(2, nowUs: hostTimeMicros()) }
        net.sync { v.handle(.videoPath(path: 1, epoch: 2, firstSeq: 0), hostIP: "127.0.0.1") }
        frame(100, key: true, 50_000)
        #expect(Self.wait { shownIds().last == 100 })

        // The host gives the path up; then it offers another one, which the viewer drops for a third.
        net.sync { v.handle(.videoPath(path: 0, epoch: 2, firstSeq: 0), hostIP: "127.0.0.1") }
        #expect(net.sync { !v.active && paths == [true, false] })
        net.sync { v.handle(host.offer, hostIP: "127.0.0.1"); v.handle(host.offer, hostIP: "127.0.0.1") }
        // Epochs go on counting: an old one is an error.
        net.sync { v.handle(.videoPath(path: 1, epoch: 2, firstSeq: 0), hostIP: "127.0.0.1") }
        #expect(host.answers.last == .close(epoch: 0, reason: 3))
        v.stop()
        let said = host.answers.count
        net.sync { v.handle(host.offer, hostIP: "127.0.0.1") }
        #expect(host.answers.count == said, "nothing after the end")
    }

    @Test func offersWithNonsense() {
        let q = DispatchQueue(label: "test.net")
        var said: [UdpPathMessage] = []
        let v = UdpViewer(queue: q) { said.append($0) }
        q.sync {
            v.malformed(type: UdpPathMessage.offerType)
            v.malformed(type: UdpPathMessage.videoPathType)
            v.handle(.offer(version: 9, port: 1, connId: 42, maxDatagram: 1200, keyH2C: Self.h2c, keyC2H: Self.c2h), hostIP: "127.0.0.1")
        }
        #expect(said == [.answer(status: 1, port: 0), .close(epoch: 0, reason: 3), .answer(status: 1, port: 0)])
    }

    @Test func theSwitch() throws {
        #expect(ViewerHello.caps(clipboard: true, files: true, udp: true).contains(.udpVideo))
        #expect(!ViewerHello.caps(clipboard: true, files: true, udp: false).contains(.udpVideo))
        #expect(try JSONDecoder().decode(ViewerConfig.self, from: Data("{}".utf8)).udpVideo)
        #expect(try !JSONDecoder().decode(ViewerConfig.self, from: Data(#"{"udpVideo":false}"#.utf8)).udpVideo)
    }
}
