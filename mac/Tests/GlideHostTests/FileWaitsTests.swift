import Foundation
@testable import GlideCore
import Testing

/// macOS asks the person at this Mac before Glide may see some folders. Nobody may be there, and the look at the folder
/// doesn't return until somebody answers. Nothing else may wait for that.
@Suite struct FileWaitsTests {
    typealias Box = FilesGoOnTests.Box

    /// The question: `ask` waits until somebody answers.
    private final class Question: @unchecked Sendable {
        let asked = Box(0)
        private let answer = DispatchSemaphore(value: 0)
        func ask() { asked.with { $0 += 1 }; answer.wait(); answer.signal() }
        func answered() { answer.signal() }
    }

    /// The connection ends though the question is still open. (If it waited for the answer, that would never be.)
    private func ends(_ s: FilesGoOnTests.Session) async throws {
        let over = Box(false)
        s.down.with { $0 = true }
        s.viewer.stop(lost: true)
        s.host.stop(lost: true) { over.with { $0 = true } }
        try await FilesGoOnTests.eventually("the connection's end") { over.now }
        #expect(!s.host.busy)
    }

    /// A file that is offered to the host, which opens its folder with `open`.
    private func put(_ s: FilesGoOnTests.Session, _ id: UInt32, _ open: @escaping FileTransferEngine.OpenTarget) {
        s.host.put(id, open)
        s.host.handle(.offer(id: id, totalBytes: 1, files: [FileEntry(path: "a", size: 1, mtimeMs: 0)]))
    }

    private func pick(_ q: Question, _ said: Box<[UInt8]>, _ url: URL) -> FilePick {
        FilePick(items: [.init(url: url, name: "folder")], ready: {}, enter: { _ in q.ask(); return true }, may: { _ in true }) { status, _, _ in said.with { $0.append(status) } }
    }

    @Test func anOpenQuestionHoldsNothingUp() async throws {
        let r = try FilesGoOnTests.Rig(), s = r.connect(.never), q = Question(), said = Box([UInt8]())
        #expect(!s.host.busy)
        s.host.sendPicked(pick(q, said, r.url("from/folder")), withheld: nil)
        #expect(s.host.busy, "at once")
        try await FilesGoOnTests.eventually("the question") { q.asked.now == 1 }
        #expect(s.host.busy)
        // Cancelled, but the look at the folder still waits.
        s.host.cancelAll()
        s.host.queue.sync {}
        #expect(s.host.busy)
        // The connection ends all the same.
        try await ends(s)
        #expect(q.asked.now == 1 && said.now.isEmpty)

        // The next one waits for its turn, and asks nothing more meanwhile.
        let next = r.connect(.never)
        next.host.sendPicked(pick(q, said, r.url("from/folder")), withheld: nil)
        try await Task.sleep(nanoseconds: 100_000_000)
        #expect(next.host.busy && q.asked.now == 1 && said.now.isEmpty)
        q.answered()
        try await FilesGoOnTests.eventually("it goes on") { said.now == [FileStatus.ok] }
        await r.hangUp(next, lost: false)
    }

    /// Put, cancel, and again: one look at the folder runs, on whatever connection.
    @Test func oneFolderIsOpenedAtATime() async throws {
        let r = try FilesGoOnTests.Rig(), q = Question()
        let open: FileTransferEngine.OpenTarget = { q.ask(); throw FileFailure(FileStatus.noAccess, "no") }
        for i in 0 ..< 3 as Range<UInt32> {
            let s = r.connect(.never)
            for id in i * 10 + 1 ... i * 10 + 5 {
                put(s, id, open)
                s.host.handle(.cancel(id: id, reason: FileStatus.cancelled, detail: ""))
            }
            s.host.queue.sync {}
            try await FilesGoOnTests.eventually("the question") { q.asked.now == 1 }
            #expect(s.host.busy == (i == 0), "\(i)")
            try await ends(s)
        }
        try await Task.sleep(nanoseconds: 50_000_000)
        #expect(q.asked.now == 1)
        q.answered()
        // And then another one can.
        let s = r.connect(.never), n = Box(UInt32(100))
        try await FilesGoOnTests.eventually("another one") {
            put(s, n.with { $0 += 1; return $0 }, open)
            s.host.queue.sync {}
            return q.asked.now > 1
        }
        try await FilesGoOnTests.eventually("it is done") { !s.host.busy }
        await r.hangUp(s, lost: false)
    }

    @Test func eachComputerAndKindOnItsOwn() {
        let w = FileWaits(), a = FilePeer(key: Data([1])), b = FilePeer(key: Data([2])), caller = NSObject(), n = Box(0)
        let first = w.enter(.look, a)
        #expect(first != nil && w.enter(.open, a) != nil && w.enter(.look, b) != nil && w.enter(.look, nil) != nil)
        #expect(w.enter(.look, FilePeer(key: Data([1]), user: "u"), by: caller, again: { n.with { $0 += 1 } }) == nil)
        #expect(w.enter(.look, a, by: caller, again: { n.with { $0 += 1 } }) == nil)
        first?()
        #expect(n.now == 1, "told once")
        let second = w.enter(.look, a)
        #expect(w.enter(.look, a, by: caller, again: { n.with { $0 += 1 } }) == nil)
        w.forget(caller)
        second?()
        #expect(n.now == 1)
        // Two sets of transfers of the same computers.
        let k = KeptTransfers()
        #expect(KeptTransfers(beside: k).asks === k.asks)
    }

    /// The first of two files is here when the other side cancels.
    @Test func filesThatArrivedAreToldWhenTheRestIsCancelled() async throws {
        let r = try FilesGoOnTests.Rig(), s = r.connect(.after(400_000))
        r.send(s, true)
        try await FilesGoOnTests.eventually("the first file") { FileManager.default.fileExists(atPath: r.url("host/first.bin").path) && s.down.now }
        s.host.handle(.cancel(id: 1, reason: FileStatus.cancelled, detail: ""))
        s.host.queue.sync {}
        let here = r.hostSaid.now.compactMap { e -> (Int, UInt64, String, [String])? in
            if case let .arrived(n, b, dir, items) = e { (n, b, dir.lastPathComponent, items.map(\.lastPathComponent)) } else { nil }
        }
        #expect(here.count == 1 && here.first?.0 == 1 && here.first?.1 == 300_000 && here.first?.2 == "host" && here.first?.3.first == "first.bin", "\(here)")
        #expect(!r.hostSaid.now.contains { if case .received = $0 { true } else { false } })
        #expect(r.hostSaid.now.contains { if case .failed = $0 { true } else { false } })
        await r.hangUp(s, lost: false)
    }
}
