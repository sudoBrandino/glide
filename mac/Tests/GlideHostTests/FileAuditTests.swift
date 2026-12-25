import Foundation
import GlideCore
import Testing
@testable import glide_host

/// What a session sent reaches the audit even when the session lets go of its `SessionFiles` right
/// after `stop`, as `Session.endOnQueue` does.
@Suite struct FileAuditTests {
    final class Record: @unchecked Sendable {
        private let lock = NSLock()
        private var lines: [String] = []
        func add(_ s: String) { lock.withLock { lines.append(s) } }
        var all: [String] { lock.withLock { lines } }
    }

    /// The numbers of the offers, in their order. (All sessions of this process count together, so none is known before.)
    final class Offers: @unchecked Sendable {
        private let lock = NSLock()
        private var ids: [UInt32] = []
        func heard(_ m: FileMessage) { if case let .offer(id, _, _) = m { lock.withLock { ids.append(id) } } }
        func number(_ n: Int) throws -> UInt32 {
            for _ in 0..<1000 { if let id = lock.withLock({ ids.count >= n ? ids[n - 1] : nil }) { return id }; usleep(5_000) }
            return try #require(nil as UInt32?, "offer \(n) was never sent")
        }
    }

    @Test func sessionEndsDuringAPaste() throws {
        let dir = FileManager.default.temporaryDirectory.appendingPathComponent("glide-paste-audit-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: dir) }
        let file = dir.appendingPathComponent("big.bin")
        try Data(count: 1_000_000).write(to: file)

        let record = Record()
        let done = DispatchSemaphore(value: 0)
        weak var gone: SessionFiles?
        do {
            // A viewer that takes what it gets and never answers.
            let files = SessionFiles(sessionId: 0, viewerName: "test", config: HostFileConfig(),
                                     capsFlags: FileMessage.capsSend | FileMessage.capsClip, send: { _, _ in }, backlog: { 0 })
            files.onAudit = { sent, count, bytes, names, partial in record.add("\(sent) \(count) \(bytes) \(names) \(partial)") }
            let copied = try #require(files.copied)
            copied.announce([file])
            files.handle(.clipList(clip: 1))
            files.handle(.clipFetch(id: FileMessage.fetchIdBits | 1, clip: 1, first: 0))
            copied.queue.sync {}
            #expect(record.all.isEmpty)
            // Keep the queue busy, so that `stop` runs after the last reference here is gone.
            copied.queue.async { usleep(200_000) }
            files.stop { done.signal() }
            gone = files
        }
        #expect(done.wait(timeout: .now() + 10) == .success)
        #expect(record.all == ["true 1 \(FileMessage.sendWindow) [\"big.bin\"] true"])
        for _ in 0..<100 where gone != nil { usleep(10_000) }
        #expect(gone == nil, "not kept any longer")
    }

    @Test func sessionEndsDuringATransfer() throws {
        let dir = FileManager.default.temporaryDirectory.appendingPathComponent("glide-file-audit-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: dir) }
        let small = dir.appendingPathComponent("small.txt"), big = dir.appendingPathComponent("big.bin")
        try Data(count: 10).write(to: small)
        try Data(count: 1_000_000).write(to: big)

        let record = Record()
        let done = DispatchSemaphore(value: 0)
        weak var gone: SessionFiles?
        do {
            let offers = Offers()
            let files = SessionFiles(sessionId: 0, viewerName: "test", config: HostFileConfig(), capsFlags: FileMessage.capsSend, send: { m, _ in offers.heard(m) }, backlog: { 0 })
            files.onAudit = { sent, count, bytes, names, partial in record.add("\(sent) \(count) \(bytes) \(names) \(partial)") }
            let queue = files.engine.queue
            // The second is asked for before the first is answered: each has its own names.
            files.send([small])
            files.send([big])
            let first = try offers.number(1)
            files.handle(.answer(id: first, status: FileStatus.ok, detail: ""))
            queue.sync {}
            #expect(record.all == ["true 1 10 [\"small.txt\"] false"], "though the viewer hasn't confirmed it")
            files.handle(.done(id: first, files: 1))
            files.handle(.answer(id: try offers.number(2), status: FileStatus.ok, detail: ""))
            queue.sync {}
            // Keep the queue busy, so that `stop` runs after the last reference here is gone.
            queue.async { usleep(200_000) }
            files.stop { done.signal() }
            gone = files
        }
        #expect(done.wait(timeout: .now() + 10) == .success)
        #expect(record.all.dropFirst() == ["true 1 \(FileMessage.sendWindow) [\"big.bin\"] true"])
        for _ in 0..<100 where gone != nil { usleep(10_000) }
        #expect(gone == nil, "not kept any longer")
    }
}
