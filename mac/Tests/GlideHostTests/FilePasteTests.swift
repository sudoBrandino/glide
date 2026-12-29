import CryptoKit
import Foundation
@testable import GlideCore
import Testing

/// Files copied on the other computer, read by programs here (PROTOCOL.md §6.7, §6.8). The other end is
/// the real `FileClipHost`, and a test may change what it sends.
@Suite struct FilePasteTests {
    final class Rig: @unchecked Sendable {
        let dir: URL, host: FileClipHost, paste: FilePaste
        let events = FilesGoOnTests.Box([FilePaste.Event]()), asked = FilesGoOnTests.Box([FileMessage]()), sent = FilesGoOnTests.Box(UInt64(0))
        let names: [String]

        /// `change`: what becomes of a message on its way here (nil: it gets lost).
        init(_ files: [(String, Int)], end: FilePaste.End = .viewer, change: @escaping @Sendable (FileMessage) -> FileMessage? = { $0 }) throws {
            dir = FileManager.default.temporaryDirectory.appendingPathComponent("glide-paste-\(UUID().uuidString)")
            var tops: [String] = []
            for (i, (name, size)) in files.enumerated() {
                let u = dir.appendingPathComponent(name)
                try FileManager.default.createDirectory(at: u.deletingLastPathComponent(), withIntermediateDirectories: true)
                try FilePasteTests.contents(i, size).write(to: u)
                let top = String(name.prefix { $0 != "/" })
                if !tops.contains(top) { tops.append(top) }
            }
            names = files.map(\.0)
            host = FileClipHost(limits: FileLimits(), peer: end == .viewer ? .viewer : .host)
            paste = FilePaste(end, limits: FileLimits()) { [events] e in events.with { $0.append(e) } }
            host.send = { [paste, sent, weak host] m, bulk in
                if case let .chunk(_, _, _, d) = m { sent.with { $0 += UInt64(d.count) } }
                if let m = change(m), let m = try? FileMessage.decode(m.encoded) { paste.handle(m) }
                if case let .clipListing(clip, _, _, _, _) = m { host?.listingSent(clip) }
                if bulk { host?.kick() }
            }
            connect()
            host.announce(tops.map { dir.appendingPathComponent($0) })
        }

        deinit { paste.disconnected(); host.stop(); try? FileManager.default.removeItem(at: dir) }

        func connect() {
            paste.connected { [asked, host] m in asked.with { $0.append(m) }; host.handle(m) }
            paste.setCaps(FileMessage.capsClip | FileMessage.capsPaste)
        }

        func listing() throws -> FilePaste.Listing {
            let c = try #require(paste.current)
            return try paste.listing(gen: c.gen, clip: c.id).get()
        }

        func reader(_ l: FilePaste.Listing, _ name: String) throws -> FilePaste.Reader {
            let item = try #require(l.items.firstIndex { $0.path == name })
            return try #require(paste.reader(l, item: item))
        }

        func fetches() -> [UInt32] { asked.now.compactMap { if case let .clipFetch(_, _, first, _) = $0 { return first } else { return nil } } }
        var pasted: [FilePaste.Event] { events.now.filter { if case .pasted = $0 { return true } else { return false } } }
        var failures: [String] { events.now.compactMap { switch $0 { case let .failed(s), let .broken(s): s; default: nil } } }
    }

    static func contents(_ seed: Int, _ n: Int) -> Data { Data((0..<n).map { UInt8(truncatingIfNeeded: ($0 &* 31) ^ ($0 >> 8) ^ (seed &* 101)) }) }

    /// Everything but the contents of the files arrives.
    @Sendable static func noContents(_ m: FileMessage) -> FileMessage? {
        switch m { case .chunk, .end: nil; default: m }
    }

    static func all(_ r: FilePaste.Reader, step: Int = 70_000) throws -> Data {
        var d = Data()
        while true {
            let p = try r.read(step)
            d.append(p)
            if p.count < step { return d }
        }
    }

    private static let some = [("a.txt", 5), ("Folder/big.bin", 1_500_000), ("Folder/empty", 0), ("Folder/Sub/z", 300_000)]

    @Test(arguments: [FilePaste.End.viewer, .host]) func allFilesComeInOneStream(end: FilePaste.End) async throws {
        let r = try Rig(Self.some, end: end)
        let l = try r.listing()
        #expect(l.items.map(\.path).filter { !$0.contains(".") && !$0.hasSuffix("z") && !$0.hasSuffix("empty") } == ["Folder", "Folder/Sub"])
        #expect(r.fetches().isEmpty && r.sent.now == 0, "a list moves no contents")
        let readers = try l.files.map { try #require(r.paste.reader(l, item: $0.item)) }
        #expect(r.fetches().isEmpty, "opening a file neither")
        for (n, f) in zip(readers, l.files) {
            let name = l.items[f.item].path, i = try #require(r.names.firstIndex(of: name))
            #expect(try Self.all(n) == Self.contents(i, Self.some[i].1), "\(name)")
            #expect(try n.read(10).isEmpty, "at its end")
        }
        #expect(r.fetches() == [0])
        try await FilesGoOnTests.eventually("it is told") { r.pasted == [.pasted(files: 4, bytes: 1_800_005, names: ["a.txt", "Folder"])] }
        #expect(!r.paste.busy && r.failures.isEmpty)
    }

    @Test func aSlowProgramHoldsTheOtherSideBack() async throws {
        let r = try Rig([("big", 8 << 20)])
        let f = try r.reader(try r.listing(), "big")
        _ = try f.read(10)
        try await Task.sleep(nanoseconds: 300_000_000)
        #expect(r.sent.now <= FilePaste.readAhead + FileMessage.sendWindow + 2 * UInt64(FileMessage.chunkMax))
        #expect(try Self.all(f).count == (8 << 20) - 10)
    }

    @Test func aDamagedFileIsNeverComplete() async throws {
        let r = try Rig([("a", 600_000), ("b", 10)]) { m in
            if case let .end(id, 0, _) = m { return .end(id: id, index: 0, sha256: Data(count: 32)) }
            return m
        }
        let l = try r.listing(), f = try r.reader(l, "a")
        var got = 0
        #expect(throws: FilePaste.Failure.verify) { while true { got += try f.read(50_000).count } }
        #expect(got < 600_000)
        #expect(throws: FilePaste.Failure.verify) { try f.read(1) }
        #expect(try Self.all(try r.reader(l, "b")) == Self.contents(1, 10), "the next one is fetched anew")
        #expect(r.fetches() == [0, 1])
        try await FilesGoOnTests.eventually("it is told once") { r.failures == ["Paste stopped: a file arrived damaged. If “a” was left behind, it isn't complete."] }
    }

    @Test func aFileThatChangedEndsInAnError() async throws {
        let r = try Rig([("a", 10), ("b", 10)])
        let l = try r.listing()
        try Data("other".utf8).write(to: r.dir.appendingPathComponent("b"))
        _ = try Self.all(try r.reader(l, "a"))
        #expect(throws: FilePaste.Failure.failed(FileStatus.sourceChanged, "b")) { try r.reader(l, "b").read(10) }
        try await FilesGoOnTests.eventually("it is told") { r.failures.first?.contains("“b” changed") == true }
    }

    @Test func dataOutOfOrderIsRefused() throws {
        let r = try Rig([("a", 600_000)]) { m in
            if case let .chunk(id, i, offset, d) = m, offset > 0 { return .chunk(id: id, index: i, offset: offset + 1, data: d) }
            return m
        }
        #expect(throws: FilePaste.Failure.failed(FileStatus.protocolError, "data out of order")) { try Self.all(try r.reader(try r.listing(), "a")) }
        #expect(!r.paste.busy)
    }

    @Test func aLostConnectionEndsIt() async throws {
        let r = try Rig([("a", 8 << 20)])
        let l = try r.listing(), f = try r.reader(l, "a")
        _ = try f.read(10)
        r.paste.disconnected()
        #expect(throws: FilePaste.Failure.lost) { try Self.all(f) }
        #expect(r.paste.current == nil)
        r.connect()
        #expect(throws: FilePaste.Failure.lost) { try r.reader(l, "a").read(1) }
    }

    @Test func aReadThatWaitsCanBeEnded() async throws {
        let r = try Rig([("a", 100)]) { Self.noContents($0) }
        let f = try r.reader(try r.listing(), "a")
        Thread.detachNewThread { Thread.sleep(forTimeInterval: 0.1); f.stop() }
        #expect(throws: FilePaste.Failure.cancelled) { try f.read(1) }
        #expect(r.failures.isEmpty)
    }

    @Test func nothingArrives() throws {
        let r = try Rig([("a", 100)]) { Self.noContents($0) }
        r.paste.readTimeout = 0.2
        #expect(throws: FilePaste.Failure.timedOut) { try r.reader(try r.listing(), "a").read(1) }
        #expect(!r.paste.busy)
    }

    @Test func cancelHoldsUntilItIsPastedAgain() async throws {
        let r = try Rig([("a", 8 << 20), ("b", 10)])
        let l = try r.listing(), f = try r.reader(l, "a")
        _ = try f.read(10)
        #expect(r.paste.cancelAll())
        #expect(throws: FilePaste.Failure.cancelled) { try Self.all(f) }
        #expect(throws: FilePaste.Failure.cancelled) { try r.reader(l, "b").read(1) }
        #expect(try Self.all(try r.reader(try r.listing(), "b")).count == 10)
        #expect(r.failures == ["Paste cancelled. If “a” was left behind, it isn't complete."], "not an error, but Finder may leave the file")
    }

    @Test func switchedOffItGivesNothing() throws {
        let r = try Rig([("a", 8 << 20)])
        let l = try r.listing(), f = try r.reader(l, "a")
        _ = try f.read(10)
        r.paste.turn(on: false)
        #expect(r.paste.current == nil)
        #expect(throws: FilePaste.Failure.cancelled) { try Self.all(f) }
        #expect(throws: FilePaste.Failure.cancelled) { try r.reader(l, "a").read(1) }
    }

    @Test func skippedAndReadAgain() throws {
        let r = try Rig([("a", 10), ("b", 100_000), ("c", 3 << 20), ("d", 20)])
        let l = try r.listing()
        _ = try Self.all(try r.reader(l, "a"))
        #expect(try Self.all(try r.reader(l, "c")) == Self.contents(2, 3 << 20), "a small one between is dropped")
        #expect(r.fetches() == [0])
        #expect(try Self.all(try r.reader(l, "a")) == Self.contents(0, 10))
        #expect(try Self.all(try r.reader(l, "d")) == Self.contents(3, 20), "the first stream is right there")
        #expect(r.fetches() == [0, 0])
        #expect(try Self.all(try r.reader(l, "a")) == Self.contents(0, 10))
        #expect(try Self.all(try r.reader(l, "d")) == Self.contents(3, 20), "too much between")
        #expect(r.fetches().last == 3)
    }

    @Test func manyAtOnce() async throws {
        let files = (0..<9).map { ("f\($0)", 400_000 + $0) }
        let r = try Rig(files)
        let l = try r.listing()
        let good = await withTaskGroup(of: Bool.self) { g in
            for i in 0..<9 { g.addTask { (try? Self.all(try r.reader(l, "f\(i)"))) == Self.contents(i, 400_000 + i) } }
            return await g.reduce(0) { $0 + ($1 ? 1 : 0) }
        }
        #expect(good == 9)
    }

    @Test func aFetchThatNobodyReadsIsEnded() async throws {
        let r = try Rig([("a", 10), ("b", 10)])
        r.paste.idleFetch = 0.2
        _ = try Self.all(try r.reader(try r.listing(), "a"))
        #expect(r.paste.busy)
        try await FilesGoOnTests.eventually("it ends") { !r.paste.busy }
        // The fetch can be gone while its notification is still queued.
        await withCheckedContinuation { c in r.paste.flush { c.resume() } }
        #expect(r.pasted == [.pasted(files: 1, bytes: 10, names: ["a"])])
    }

    @Test func aListThatFails() async throws {
        let r = try Rig([("a", 10)])
        try FileManager.default.removeItem(at: r.dir.appendingPathComponent("a"))
        let c = try #require(r.paste.current)
        for _ in 0..<3 { if case .success = r.paste.listing(gen: c.gen, clip: c.id) { Issue.record("it is gone") } }
        #expect(r.asked.now.count == 1, "one paste may ask several times")
        try await FilesGoOnTests.eventually("it is told once") { r.failures.count == 1 }
        #expect(r.paste.listing(gen: c.gen + 1, clip: c.id).failure == .lost)
    }

    /// Another copy comes with a number that was used before. A fetch names only the number, so the old list is over: its
    /// fetch ends, with what arrived for it, and nothing of the new files passes for the old ones.
    @Test(arguments: [FilePaste.End.viewer, .host], [false, true]) func theSameNumberForAnotherList(end: FilePaste.End, pushedOut: Bool) throws {
        let files = FilesGoOnTests.Box([Data]()), asked = FilesGoOnTests.Box([FileMessage]())
        let p = FilePaste(end, limits: FileLimits()) { _ in }
        // Sends everything at once.
        p.connected { [weak p] m in
            asked.with { $0.append(m) }
            let all = files.now
            switch m {
            case let .clipList(clip):
                p?.handle(.clipListing(clip: clip, status: 0, detail: "", totalBytes: UInt64(all.reduce(0) { $0 + $1.count }), files: all.enumerated().map { FileEntry(path: "f\($0)", size: UInt64($1.count), mtimeMs: 1) }))
            case let .clipFetch(id, _, first, _):
                for (i, d) in all.enumerated().dropFirst(Int(first)) {
                    p?.handle(.chunk(id: id, index: UInt32(i), offset: 0, data: d))
                    p?.handle(.end(id: id, index: UInt32(i), sha256: Data(SHA256.hash(data: d))))
                }
            default: break
            }
        }
        p.setCaps(end.capsBit)
        func copy(_ clip: UInt32, _ d: [Data]) throws -> FilePaste.Listing {
            files.with { $0 = d }
            p.handle(.clip(clip: clip, items: UInt32(d.count)))
            return try p.listing(gen: try #require(p.current).gen, clip: clip).get()
        }
        let before = [Self.contents(1, 10), Self.contents(2, 100_000), Self.contents(3, 10)], after = [Self.contents(4, 20), Self.contents(5, 50_000), Self.contents(6, 10)]
        let old = try copy(7, before)
        let half = try #require(p.reader(old, item: 1))
        #expect(try half.read(0).isEmpty)
        #expect(try Self.all(try #require(p.reader(old, item: 0))) == before[0])
        #expect(p.busy, "its fetch waits for whoever reads the next file")
        if pushedOut { for n in 1...4 as ClosedRange<UInt32> { _ = try copy(n, before) } }

        let new = try copy(7, after)
        #expect(!p.busy)
        #expect(asked.now.contains { if case .cancel = $0 { true } else { false } })
        #expect(throws: FilePaste.Failure.failed(FileStatus.sourceChanged, "")) { try half.read(1) }
        #expect(throws: FilePaste.Failure.failed(FileStatus.sourceChanged, "")) { try p.reader(old, item: 2)?.read(1) }
        for i in 0..<3 { #expect(try Self.all(try #require(p.reader(new, item: i))) == after[i]) }
        p.disconnected()
    }

    @Test func namesAreSafeAndUnique() throws {
        func list(_ paths: [String]) -> Result<FilePaste.Listing, FileFailure> {
            FilePaste.listing(.viewer, 1, 1, UInt64(paths.count), paths.map { FileEntry(path: $0, size: 1, mtimeMs: 0) }, FileLimits())
        }
        let l = try list(["a", "A", "Dir/x", "dir/X", "dir/y", "._a", "Dir/b\u{308}", "dir/\u{1e07}", "a (2)"]).get()
        #expect(l.items.map(\.path) == ["a", "A (2)", "Dir", "Dir/x", "Dir/X (2)", "Dir/y", "_._a", "Dir/b\u{308}", "Dir/\u{1e07}", "a (2) (2)"])
        #expect(l.files.map { l.items[$0.item].file } == Array(0..<9))
        for bad in ["../a", "/a", "a/../b", (0..<20).map { _ in String(repeating: "x", count: 50) }.joined(separator: "/")] {
            guard case .failure = list([bad]) else { Issue.record("\(bad)"); continue }
        }
    }
}

private extension Result {
    var failure: Failure? { if case let .failure(f) = self { return f } else { return nil } }
}
