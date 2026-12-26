import CryptoKit
import Foundation
@testable import GlideCore
import Testing

/// What the other computer says about files while this one is busy: long lists cost their hash once, and only so much waits
/// (PROTOCOL.md §6).
@Suite struct FilesWaitingTests {
    typealias Box = FilesGoOnTests.Box
    static let long = 1000

    static func list(_ n: Int) -> [FileEntry] { (0..<n).map { FileEntry(path: "Folder/a file with a name \($0)", size: 0, mtimeMs: 1) } }

    /// A transfer engine whose queue can be held up, as by a slow disk.
    final class Rig: @unchecked Sendable {
        let dir = FileManager.default.temporaryDirectory.appendingPathComponent("glide-waiting-\(UUID().uuidString)")
        let engine: FileTransferEngine, kept: KeptTransfers
        let sent = Box([FileMessage]()), events = Box([FileTransferEngine.Event]())
        private let gate = DispatchSemaphore(value: 0)

        init(_ kept: KeptTransfers = KeptTransfers(), host: Bool = true, limits: FileLimits = FileLimits()) {
            self.kept = kept
            engine = FileTransferEngine(config: .init(downloadDir: dir, limits: limits, hostRole: host, mark: { _ in }, kept: kept))
            engine.send = { [sent] m, _ in sent.with { $0.append(m) } }
            engine.onEvent = { [events] e in events.with { $0.append(e) } }
            engine.identify(FilesGoOnTests.viewer)
        }

        deinit { try? FileManager.default.removeItem(at: dir) }

        func hold() { engine.queue.async { [gate] in gate.wait() } }
        func goOn() { gate.signal(); done() }
        func done() { engine.queue.sync {} }
        func stop(lost: Bool) { let s = DispatchSemaphore(value: 0); engine.stop(lost: lost) { s.signal() }; s.wait() }

        /// The answers to `resume`.
        var answers: [UInt8] { sent.now.compactMap { if case let .resumeAt(_, s, _, _, _) = $0 { s } else { nil } } }
    }

    /// Both directions, with a long list. The hash is made once, however often the other side asks, and with whatever.
    @Test(arguments: [true, false]) func aLongListIsHashedOnce(toHost: Bool) throws {
        let kept = KeptTransfers(), files = Self.list(Self.long), id: UInt32 = toHost ? 1 : FileMessage.hostIdBit | 1
        let made: () -> Int, offer: Data
        if toHost {
            let first = Rig(kept)
            first.engine.handle(.offer(id: id, totalBytes: 0, files: files))
            first.done()
            let i = try #require(first.engine.inc)
            first.stop(lost: true)
            (made, offer) = ({ i.offerHash.made }, FileMessage.offer(id: id, totalBytes: 0, files: files).fingerprint)
        } else {
            let o = FileOutgoing(id: id, FileCollection(files: files.map { FileSource(url: URL(fileURLWithPath: "/nowhere"), entry: $0) }))
            kept.put(.init(who: FilesGoOnTests.viewer, og: o, copied: true, until: kept.deadline), epoch: kept.epoch)
            (made, offer) = ({ o.offerHash.made }, o.offer.fingerprint)
        }
        #expect(made() == 1)

        let r = Rig(kept), locked = Box(true)
        r.engine.withheldCopied = { locked.now ? "locked" : nil }
        for n in 0..<200 {
            r.engine.handle(.resume(id: id, offer: Data(repeating: UInt8(n % 256), count: 32), index: 0, offset: 0))
            r.done()
        }
        #expect(r.answers == Array(repeating: FileStatus.nothing, count: 200))
        if !toHost {
            for _ in 0..<200 {
                r.engine.handle(.resume(id: id, offer: offer, index: 0, offset: 0))
                r.done()
            }
            #expect(r.answers.suffix(200).allSatisfy { $0 == FileStatus.later }, "a locked host keeps it")
            locked.with { $0 = false }
        }
        r.engine.handle(.resume(id: id, offer: offer, index: 0, offset: 0))
        r.done()
        #expect(r.answers.last == FileStatus.ok && made() == 1)
        r.stop(lost: false)
    }

    /// A viewer asks for the same thing on every connection, and each time the host can say "not now".
    @Test func theViewerHashesItOnceToo() throws {
        let kept = KeptTransfers(), o = FileOutgoing(id: 1, FileCollection(files: Self.list(Self.long).map { FileSource(url: URL(fileURLWithPath: "/nowhere"), entry: $0) }))
        kept.put(.init(who: FilesGoOnTests.viewer, og: o, copied: false, until: kept.deadline), epoch: kept.epoch)
        let r = Rig(kept, host: false)
        r.engine.askAgain = 60
        for n in 1...100 {
            r.engine.handle(.caps(flags: FilesGoOnTests.caps, maxTotalBytes: .max, maxFiles: 10_000))
            r.engine.handle(.resumeAt(id: 1, status: FileStatus.later, detail: "", index: 0, offset: 0))
            r.done()
            #expect(r.sent.now.filter { if case .resume(1, _, 0, 0) = $0 { true } else { false } }.count == n)
        }
        #expect(o.offerHash.made == 1)
        r.stop(lost: false)
    }

    @Test func ofEachQuestionOnlyTheNewestWaits() {
        let r = Rig(limits: FileLimits(maxTotalBytes: 100, maxFiles: 10))
        r.hold()
        for n in 1...1000 as ClosedRange<UInt32> {
            for id in [n, FileMessage.hostIdBit | n] { r.engine.handle(.resume(id: id, offer: Data(count: 32), index: 0, offset: 0)) }
            r.engine.handle(.caps(flags: FileMessage.capsReceive, maxTotalBytes: 5, maxFiles: n))
        }
        #expect(r.engine.waiting.waiting == 0)
        r.goOn()
        let ids = r.sent.now.compactMap { if case let .resumeAt(id, _, _, _, _) = $0 { id } else { nil } }
        #expect(ids == [1000, FileMessage.hostIdBit | 1000], "one for each direction")
        #expect(r.engine.peerLimits == FileLimits(maxTotalBytes: 5, maxFiles: 1000))
        r.engine.handle(.resume(id: 7, offer: Data(count: 32), index: 0, offset: 0))
        r.done()
        #expect(r.answers.count == 3, "and the next one gets its answer")
        r.stop(lost: false)
    }

    /// Everything of a transfer in each direction can be there before the disk has written anything.
    @Test func aSlowDiskLosesNothing() throws {
        let n = 300, r = Rig(limits: FileLimits(maxTotalBytes: 1 << 20, maxFiles: 300)), one = Data([7]), sha = Data(SHA256.hash(data: one))
        r.hold()
        r.engine.handle(.offer(id: 1, totalBytes: UInt64(n), files: (0..<n).map { FileEntry(path: "\($0)", size: 1, mtimeMs: 1) }))
        for i in 0..<UInt32(n) {
            r.engine.handle(.chunk(id: 1, index: i, offset: 0, data: one))
            r.engine.handle(.end(id: 1, index: i, sha256: sha))
            for _ in 0..<2 { r.engine.handle(.ack(id: FileMessage.hostIdBit | 1, bytes: UInt64(i))) }
        }
        #expect(r.engine.waiting.waiting == 4 * n + 1)
        r.goOn()
        #expect(r.engine.waiting.waiting == 0)
        #expect(r.events.now.contains { if case .received(n, _, _, _) = $0 { true } else { false } })
        r.stop(lost: false)

        // The same for all pastes that can run at once.
        let clip = FileBacklog(FileLimits(maxTotalBytes: 1, maxFiles: n), transfers: FileClipHost.maxFetches)
        #expect((0 ..< FileClipHost.maxFetches * 2 * n).allSatisfy { _ in clip.enter(.ack(id: 1, bytes: 0)) })
    }

    /// Small messages count like file data. The transfer that is on its way ends, and the next one is welcome.
    @Test(arguments: [FileMessage.done(id: 9, files: 0), .end(id: 1, index: 5, sha256: Data(count: 32)), .cancel(id: 9, reason: 7, detail: String(repeating: "x", count: 60_000))])
    func onlySoMuchWaits(_ m: FileMessage) {
        let r = Rig(limits: FileLimits(maxTotalBytes: 100, maxFiles: 10)), most = r.engine.waiting.most
        let offer = { (id: UInt32) in r.engine.handle(.offer(id: id, totalBytes: 1, files: [FileEntry(path: "a", size: 1, mtimeMs: 1)])) }
        offer(1)
        r.done()
        r.hold()
        for _ in 0 ..< 3 * most { r.engine.handle(m) }
        #expect(r.engine.waiting.waiting <= most && r.engine.waiting.waiting > 0)
        r.goOn()
        #expect(r.engine.waiting.waiting == 0 && r.engine.inc == nil)
        #expect(r.sent.now.filter { if case .cancel(1, FileStatus.protocolError, _) = $0 { true } else { false } }.count == 1)
        offer(2)
        r.done()
        r.engine.handle(.chunk(id: 2, index: 0, offset: 0, data: Data([1])))
        r.engine.handle(.end(id: 2, index: 0, sha256: Data(SHA256.hash(data: Data([1])))))
        r.done()
        #expect(r.sent.now.contains { if case .done(2, 1) = $0 { true } else { false } })
        r.stop(lost: false)
    }

    @Test func onlySoMuchWaitsForAPaste() {
        let h = FileClipHost(limits: FileLimits(maxTotalBytes: 100, maxFiles: 10)), gate = DispatchSemaphore(value: 0), answers = Box(0)
        h.send = { m, _ in if case .cancel = m { answers.with { $0 += 1 } } }
        h.queue.async { gate.wait() }
        for n in 0 ..< UInt32(3 * h.waiting.most) { h.handle(.clipFetch(id: FileMessage.fetchIdBits | (n + 1), clip: 1, first: 0)) }
        #expect(h.waiting.waiting == h.waiting.most)
        gate.signal()
        h.queue.sync {}
        #expect(h.waiting.waiting == 0 && answers.now == h.waiting.most)
        h.stop()
    }

    /// One look at the clipboard for all who ask before it.
    @Test func oneListForAllWhoAsk() {
        let looks = Box([() -> Void]()), sent = Box([FileMessage]())
        let v = ViewerFiles(.init(downloadDir: FileManager.default.temporaryDirectory, peer: "Gaming PC"), send: { m, done in sent.with { $0.append(m) }; done?() }, canSendBulk: { true })
        v.beforeListing = { list in looks.with { $0.append(list) } }
        v.handle(.caps(flags: FileMessage.capsReceive | FileMessage.capsPaste, maxTotalBytes: 100, maxFiles: 10))
        for _ in 0..<100 { v.handle(.clipList(clip: 1)) }
        #expect(looks.now.count == 1)
        looks.now[0]()
        v.handle(.clipList(clip: 1))
        #expect(looks.now.count == 2, "asked again afterwards")
        for n in 2...100 as ClosedRange<UInt32> { v.handle(.clipList(clip: n)) }
        #expect(looks.now.count == 1 + 2 * FileClipHost.clipsKept)
        v.stop()
    }
}
