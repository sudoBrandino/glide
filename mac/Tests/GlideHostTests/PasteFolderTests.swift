import Foundation
@testable import GlideCore
import Testing

/// Files copied on the other computer, as the folder this Mac's programs read (PROTOCOL.md §6.7, §6.8).
@Suite struct PasteFolderTests {
    static let mark = Data("a mark".utf8)

    final class Rig {
        let from: FilePasteTests.Rig, folder: PasteFolder
        init(_ files: [(String, Int)], change: @escaping @Sendable (FileMessage) -> FileMessage? = { $0 }) throws {
            from = try FilePasteTests.Rig(files, change: change)
            folder = PasteFolder(from.paste, mark: PasteFolderTests.mark)
        }
        deinit { folder.stop() }

        func id(_ path: String) throws -> UInt64 {
            // Not by letters: an accent at the start of a name makes one of it and the slash.
            try path.unicodeScalars.split(separator: "/").reduce(NfsAnswers.root) { try #require(folder.child($0, String($1)), "\(path)") }
        }

        func read(_ id: UInt64, _ offset: UInt64, _ count: Int) async -> Result<Data, NfsStatus> {
            await withCheckedContinuation { c in folder.read(id, offset: offset, count: count) { c.resume(returning: $0) } }
        }
    }

    private static let some = [("a.txt", 5), ("Folder/big.bin", 1_500_000), ("Folder/empty", 0), ("Folder/Sub/z", 300_000)]

    @Test func theNamesAreThereWithoutTheContents() throws {
        let r = try Rig(Self.some)
        let l = try r.from.listing()
        #expect(r.folder.place(l) == ["1/a.txt", "1/Folder"])
        #expect(r.folder.place(l) == ["1/a.txt", "1/Folder"], "the same clip stays where it is")
        let big = try #require(r.folder.node(try r.id("1/Folder/big.bin")))
        #expect(!big.isDir && big.size == 1_500_000 && big.mtimeMs > 0)
        #expect(try #require(r.folder.node(try r.id("1/Folder/Sub"))).isDir)
        #expect(r.folder.child(try r.id("1"), "b") == nil)
        #expect(r.from.fetches().isEmpty && r.from.sent.now == 0)
    }

    @Test func namesAreFoundHoweverAccentsAreWritten() throws {
        let r = try Rig([("Ordner \u{fc}/\u{e4}", 5)])
        _ = r.folder.place(try r.from.listing())
        #expect(try r.id("1/Ordner u\u{308}/a\u{308}") == r.id("1/Ordner \u{fc}/\u{e4}"))
    }

    @Test func everythingHasItsMark() async throws {
        let r = try Rig(Self.some)
        _ = r.folder.place(try r.from.listing())
        for m in ["1/._a.txt", "1/._Folder", "1/Folder/._empty", "1/Folder/._Sub", "1/Folder/Sub/._z"] {
            let id = try r.id(m)
            #expect(r.folder.node(id)?.size == UInt64(Self.mark.count))
            #expect(await r.read(id, 2, 3) == .success(Self.mark.dropFirst(2).prefix(3)))
        }
        #expect(r.from.fetches().isEmpty)
    }

    /// The other computer chooses the names. None may take the place of a mark, also not where Swift sees one letter in
    /// what are two for the disk.
    @Test(arguments: ["", "\u{301}", "\u{FE0F}"]) func noNameReplacesAMark(first: String) async throws {
        let name = first + "app"
        let files = [name, "._" + name, "d/" + name, "d/._" + name].map { FileEntry(path: $0, size: 3, mtimeMs: 1) }
        let l = try FilePaste.listing(.viewer, 1, 1, 12, files, FileLimits()).get()
        let r = try Rig([("a", 1)])
        #expect(r.folder.place(l).count == 3)
        for m in ["1/._" + name, "1/d/._" + name] {
            #expect(await r.read(try r.id(m), 0, 6) == .success(Self.mark))
        }
        #expect(try r.folder.node(r.id("1/_._" + name))?.size == 3)
        #expect(try r.folder.node(r.id("1/d/" + name))?.isDir == false, "in its folder, not in a name with a slash in it")
    }

    /// Such a list never comes out of `FilePaste.listing`. If it did, nothing would be pasted instead of something unmarked.
    @Test(arguments: [["a", "._a"], ["._a", "a"], ["d/a"]]) func whatCantBeMarkedIsNotThere(names: [String]) throws {
        let r = try Rig([("a", 1)])
        let items = names.enumerated().map { FilePaste.Item(path: $1, file: $0, size: 1) }
        #expect(r.folder.place(.init(gen: 1, clip: 1, items: items, files: items.indices.map { (1, $0) })).isEmpty)
        #expect(r.folder.children(NfsAnswers.root).count == 2, "only what Spotlight looks for, and what Glide reads itself")
    }

    /// The kernel asks for several parts at once, and they arrive in any order.
    @Test func readsInAnyOrderGetTheRightBytes() async throws {
        let r = try Rig(Self.some)
        _ = r.folder.place(try r.from.listing())
        let id = try r.id("1/Folder/big.bin"), want = FilePasteTests.contents(1, 1_500_000), step = 131_072
        let got = await withTaskGroup(of: (Int, Result<Data, NfsStatus>).self) { g in
            for at in stride(from: 0, to: want.count, by: step).reversed() { g.addTask { [folder = r.folder] in
                (at, await withCheckedContinuation { c in folder.read(id, offset: UInt64(at), count: min(step, want.count - at)) { c.resume(returning: $0) } })
            } }
            return await g.reduce(into: [Int: Data]()) { $0[$1.0] = try? $1.1.get() }
        }
        #expect(got.sorted { $0.key < $1.key }.reduce(into: Data()) { $0 += $1.value } == want)
        #expect(await r.read(id, 700_000, 1000) == .success(want.dropFirst(700_000).prefix(1000)), "again")
        #expect(r.from.fetches().count == 1, "in one stream")
        try await FilesGoOnTests.eventually("the rest is let go") { !r.from.paste.busy || r.from.fetches().count == 1 }
    }

    @Test func jumpingInAFileWorksInBothDirections() async throws {
        let n = 6 << 20, r = try Rig([("f", n)])
        _ = r.folder.place(try r.from.listing())
        let id = try r.id("1/f"), want = FilePasteTests.contents(0, n)
        for at in [0, n - 1000, 10, 3_000_000] {
            #expect(await r.read(id, UInt64(at), 1000) == .success(want.dropFirst(at).prefix(1000)), "at \(at)")
        }
    }

    /// Finder copies a folder with more files than are read at once.
    @Test(.timeLimit(.minutes(1))) func manySmallFilesDontWaitForEachOther() async throws {
        let files = (0..<150).map { ("many/\($0)", 100 + $0) }
        let r = try Rig(files)
        _ = r.folder.place(try r.from.listing())
        let t0 = FilePaste.now()
        for (i, f) in files.enumerated() {
            #expect(await r.read(try r.id("1/" + f.0), 0, f.1) == .success(FilePasteTests.contents(i, f.1)))
        }
        #expect(FilePaste.now() - t0 < 15)
    }

    @Test func whatCantBeReadWholeIsAnError() async throws {
        let r = try Rig([("a", 600_000)]) { m in
            if case let .end(id, 0, _) = m { return .end(id: id, index: 0, sha256: Data(count: 32)) }
            return m
        }
        _ = r.folder.place(try r.from.listing())
        #expect(await r.read(try r.id("1/a"), 0, 600_000) == .failure(.io))
        #expect(await r.read(try r.id("1/a"), 599_999, 1) == .failure(.io))
    }

    @Test func theEndLeavesNobodyWaiting() async throws {
        let r = try Rig([("a", 600_000)]) { FilePasteTests.noContents($0) }
        _ = r.folder.place(try r.from.listing())
        let id = try r.id("1/a"), folder = r.folder
        async let waits = r.read(id, 0, 1000)
        try await Task.sleep(nanoseconds: 200_000_000)
        folder.stop()
        #expect(await waits != .success(Data()))
    }

    /// The kernel asks again and again while the connection is away, and the file goes on where it was.
    @Test(.timeLimit(.minutes(1))) func aCopyGoesOnAfterALoss() async throws {
        let r = PasteGoesOnTests.Rig([1_000_000, 100])
        r.there.stopsAfter = 300_000
        r.connect()
        let folder = PasteFolder(r.paste, mark: Self.mark), l = try await r.list()
        #expect(folder.place(l) == ["1/f0", "1/f1"])
        let top = try #require(folder.child(NfsAnswers.root, "1")), f = try #require(folder.child(top, "f0"))
        @Sendable func read(_ at: Int, _ n: Int) async -> Result<Data, NfsStatus> {
            await withCheckedContinuation { c in folder.read(f, offset: UInt64(at), count: n) { c.resume(returning: $0) } }
        }
        #expect(await read(0, 100_000) == .success(r.there.files[0].prefix(100_000)))
        async let waits = read(100_000, 900_000)
        try await FilesGoOnTests.eventually("a part of it is there") { r.paste.progress.first?.done == 300_000 }
        r.lose()
        try await Task.sleep(nanoseconds: 300_000_000)
        #expect(folder.idle == 0, "so the folder stays mounted")
        r.there.stopsAfter = .max
        r.connect()
        #expect(await waits == .success(r.there.files[0].dropFirst(100_000)))
        #expect(r.fetches().first == [0, 300_000])
        // It is still the same clip, so the paths that programs have are good.
        #expect(folder.place(l) == ["1/f0", "1/f1"])
        folder.stop()
    }

    /// The other computer is there but sends nothing, for example because macOS asks somebody there. The kernel asks again
    /// and again, as macOS does, and gets an error before macOS would give up the whole folder.
    @Test(.timeLimit(.minutes(1))) func aStandstillEndsWithAnError() async throws {
        let silent = FilesGoOnTests.Box(true)
        let r = try Rig([("a", 1_000_000)]) { silent.now ? FilePasteTests.noContents($0) : $0 }
        (r.folder.patience, r.folder.limit, r.folder.hold, r.from.paste.quietAfter) = (0.2, 1.5, 1, 0.3)
        _ = r.folder.place(try r.from.listing())
        let id = try r.id("1/a"), folder = r.folder, t0 = FilePaste.now(), told = FilesGoOnTests.Box(0)
        @Sendable func kernel(_ at: UInt64, _ pause: UInt64) async -> Result<Data, NfsStatus> {
            while true {
                let a = await withCheckedContinuation { c in folder.read(id, offset: at, count: 1000) { c.resume(returning: $0) } }
                guard a == .failure(.tryLater) else { return a }
                told.with { $0 += 1 }
                try? await Task.sleep(nanoseconds: pause * 1_000_000)
            }
        }
        async let one = kernel(0, 100), two = kernel(1000, 1300)
        #expect(await one == .failure(.io))
        #expect(FilePaste.now() - t0 >= 1.5 && FilePaste.now() - t0 < 5)
        #expect(await two == .failure(.io), "it asked later, and nothing is fetched for it again")
        #expect(told.now >= 2 && r.from.fetches().count == 1)
        #expect(r.from.events.now.contains(.broken("Paste stopped: the other computer stopped answering. If “a” was left behind, it isn't complete.")))
        #expect(r.from.events.now.filter { $0 == .quiet }.count == 1, "the person heard long before")
        silent.with { $0 = false }
        let t1 = FilePaste.now()
        #expect(await kernel(0, 100) == .failure(.io) && FilePaste.now() - t1 < 0.5, "Finder's second try doesn't wait again")
        try? await Task.sleep(nanoseconds: 1_200_000_000)
        #expect(await kernel(0, 100) == .success(FilePasteTests.contents(0, 1000)), "the next try has a new chance")
    }

    @Test func aCopyThatCantGoOnFails() async throws {
        let r = PasteGoesOnTests.Rig([1_000_000])
        r.there.stopsAfter = 300_000
        r.connect()
        let folder = PasteFolder(r.paste, mark: Self.mark)
        _ = folder.place(try await r.list())
        let top = try #require(folder.child(NfsAnswers.root, "1")), f = try #require(folder.child(top, "f0"))
        async let waits = withCheckedContinuation { c in folder.read(f, offset: 0, count: 1_000_000) { c.resume(returning: $0) } }
        try await FilesGoOnTests.eventually("a part of it is there") { r.paste.progress.first?.done == 300_000 }
        r.lose()
        r.connect(caps: FileMessage.capsClip)
        #expect(await waits == .failure(.io), "at once, not after a while")
        folder.stop()
    }

    @Test func onlyTheLastClipsStay() throws {
        let r = try Rig([("a", 1)])
        let l = try r.from.listing()
        var first: UInt64?
        for i in 0...PasteFolder.clipsKept {
            let same = FilePaste.Listing(gen: l.gen, clip: l.clip, items: l.items, files: l.files)
            #expect(r.folder.place(same) == ["\(i + 1)/a"])
            if i == 0 { first = try r.id("1/a") }
        }
        #expect(r.folder.child(NfsAnswers.root, "1") == nil && r.folder.node(first!) == nil)
        #expect(try r.folder.node(r.id("2/a")) != nil)
        #expect(r.folder.children(NfsAnswers.root).count == PasteFolder.clipsKept + 2)
    }
}
