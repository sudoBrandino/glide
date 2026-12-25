import Foundation
@testable import GlideCore
import Testing

/// The folder with the other computer's files: when it is there, and that nothing of it stays (PROTOCOL.md §6.7, §6.8).
/// Without macOS's part, which a test can't ask for.
@Suite(.serialized) struct PasteMountTests {
    final class Rig {
        let from: FilePasteTests.Rig, mount: PasteMount, parent: URL
        let mounted = FilesGoOnTests.Box([String]()), removed = FilesGoOnTests.Box([String]())

        init(_ files: [(String, Int)] = [("a.txt", 5), ("Folder/b", 10)], works: Bool = true, change: @escaping @Sendable (FileMessage) -> FileMessage? = { $0 }) throws {
            from = try FilePasteTests.Rig(files, change: change)
            // Short, because of the socket.
            parent = URL(fileURLWithPath: "/tmp/gp-\(UInt32.random(in: 0 ... .max))")
            try FileManager.default.createDirectory(at: parent, withIntermediateDirectories: true)
            mount = PasteMount(from.paste, mark: Data("a mark".utf8), system: .init(keeper: { [removed] dir in
                { removed.with { $0.append(dir) }; for f in ["s", "m"] { try? FileManager.default.removeItem(atPath: dir + "/" + f) }; rmdir(dir) }
            }, mount: { [mounted] dir in mounted.with { $0.append(dir) }; return works }, parent: parent))
        }
        deinit { mount.end(); try? FileManager.default.removeItem(at: parent) }

        func ready() async -> Bool { await withCheckedContinuation { c in mount.prepare { c.resume(returning: $0) } } }
        var left: [String] { (try? FileManager.default.contentsOfDirectory(atPath: parent.path)) ?? [] }
    }

    @Test func thePathsAreInTheFolder() async throws {
        let r = try Rig()
        #expect(await r.ready())
        #expect(await r.ready(), "a second time it is there already")
        #expect(r.mounted.now.count == 1 && r.from.asked.now.isEmpty, "copying asks for nothing, not even for the names")
        let c = try #require(r.from.paste.current)
        #expect(c.items == 2)
        let dir = try #require(r.mounted.now.first)
        #expect(try r.mount.files(c, wait: 5).get().map(\.path) == [dir + "/m/1/a.txt", dir + "/m/1/Folder"])
        #expect(r.from.sent.now == 0, "names, no contents")
        r.mount.end()
        try await FilesGoOnTests.eventually("nothing stays") { r.left.isEmpty }
        #expect(await !r.ready(), "it is over")
    }

    @Test func aPasteRightAfterTheCopyWaits() throws {
        let r = try Rig()
        r.mount.prepare { _ in }
        #expect(try r.mount.files(#require(r.from.paste.current), wait: 5).get().count == 2)
    }

    /// The other computer may be slow or say nothing at all. Glide's own window waits too, so not for long.
    @Test func aPasteDoesntWaitForEver() async throws {
        let late = FilesGoOnTests.Box([FileMessage]())
        let r = try Rig(change: { m in
            guard case .clipListing = m else { return m }
            late.with { $0.append(m) }
            return nil
        })
        _ = await r.ready()
        let c = try #require(r.from.paste.current), t0 = FilePaste.now()
        #expect(r.mount.files(c, wait: 0.2) == .failure(.slow))
        #expect(FilePaste.now() - t0 < 2)
        try await FilesGoOnTests.eventually("it was asked") { !late.now.isEmpty }
        late.now.forEach(r.from.paste.handle)
        #expect(try r.mount.files(c, wait: 0.2).get().count == 2, "the next try has it")
        #expect(late.now.count == 1)
    }

    /// The person copied one thing there. What arrives as three is not what they expect to paste.
    @Test func moreThanWasCopiedIsRefused() async throws {
        let r = try Rig([("a", 1), ("b", 1), ("c", 1)], change: { m in
            if case let .clip(clip, items) = m, items > 0 { return .clip(clip: clip, items: 1) }
            return m
        })
        _ = await r.ready()
        #expect(r.mount.files(try #require(r.from.paste.current), wait: 5) == .failure(.others))
    }

    @Test func whenNothingCanBePastedTheFolderGoes() async throws {
        let r = try Rig()
        r.mount.linger = 0.2
        _ = await r.ready()
        _ = r.mount.files(try #require(r.from.paste.current), wait: 5)
        try await Task.sleep(nanoseconds: 500_000_000)
        #expect(r.removed.now.isEmpty, "the files are still on the clipboard")
        r.mount.release()
        try await FilesGoOnTests.eventually("it goes") { r.removed.now.count == 1 && r.left.isEmpty }
        #expect(await r.ready())
        #expect(r.mounted.now.count == 2, "and comes back")
    }

    @Test func whatMacOSRefusesIsTriedOnceMore() async throws {
        let r = try Rig(works: false)
        #expect(await !r.ready())
        #expect(PasteMount.works && r.left.isEmpty)
        #expect(r.mount.files(try #require(r.from.paste.current), wait: 1) == .failure(.told))
        #expect(await !r.ready())
        #expect(!PasteMount.works && r.left.isEmpty)
        let good = try Rig()
        #expect(await good.ready())
        #expect(PasteMount.works)
    }

    /// The real script, on a folder that nothing is mounted on.
    @Test func theScriptTakesTheFolderAway() throws {
        let dir = "/tmp/gp-\(UInt32.random(in: 0 ... .max))"
        for d in [dir, dir + "/m"] { #expect(mkdir(d, 0o700) == 0) }
        FileManager.default.createFile(atPath: dir + "/s", contents: nil)
        let remove = try #require(PasteMount.System.mac.keeper(dir))
        Thread.sleep(forTimeInterval: 0.3)
        #expect(FileManager.default.fileExists(atPath: dir + "/s"), "not while Glide is there")
        remove()
        #expect(!FileManager.default.fileExists(atPath: dir))
    }

    @Test func theNextStartTidiesUp() throws {
        let r = try Rig()
        let gone = Process()
        gone.executableURL = URL(fileURLWithPath: "/bin/sh")
        gone.arguments = ["-c", "exit 0"]
        try gone.run(); gone.waitUntilExit()
        let mine = "\(PasteMount.prefix)\(getpid()).x", others = "\(PasteMount.prefix)\(gone.processIdentifier).x"
        for d in [mine, others, "something else"] { try FileManager.default.createDirectory(at: r.parent.appendingPathComponent(d + "/m"), withIntermediateDirectories: true) }
        PasteMount.tidy(.init(keeper: { [removed = r.removed] dir in { removed.with { $0.append(dir) } } }, mount: { _ in false }, parent: r.parent))
        #expect(r.removed.now == [r.parent.path + "/" + others])
    }

    /// What macOS took for the mark in the trial, byte for byte.
    @Test func theMarkIsAFileForMacOS() {
        let d = AppleDouble.file([("com.apple.quarantine", Data("0081;00000000;Glide;".utf8))])
        #expect(d.count == 120 + 32 + 20)
        #expect(d.prefix(8) == Data([0, 5, 0x16, 7, 0, 2, 0, 0]))
        #expect(d.suffix(20) == Data("0081;00000000;Glide;".utf8))
        #expect(d.dropFirst(84).prefix(4) == Data("ATTR".utf8))
        #expect(d.dropFirst(120).prefix(8) == Data([0, 0, 0, 152, 0, 0, 0, 20]), "where the value is, and how long")
    }
}
