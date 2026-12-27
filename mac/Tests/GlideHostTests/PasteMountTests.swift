import Foundation
@testable import GlideCore
import Testing

/// The folder with the other computer's files: when it is there, and that nothing of it stays (PROTOCOL.md §6.7, §6.8).
/// Without macOS's part, which a test can't ask for.
@Suite(.serialized) struct PasteMountTests {
    final class Rig {
        let from: FilePasteTests.Rig, mount: PasteMount, parent: URL, system: PasteMount.System
        let mounted = FilesGoOnTests.Box([String]()), removed = FilesGoOnTests.Box([String]())

        /// What Glide's read in the folder finds, nil while macOS asks, and which files it read.
        let look = FilesGoOnTests.Box<PasteMount.Look?>(.may), reads = FilesGoOnTests.Box([String]())
        let asked = FilesGoOnTests.Box(0)
        /// The folders that macOS gave up.
        let lost = FilesGoOnTests.Box(Set<String>())
        func loseAll() { lost.with { $0.formUnion(mounted.now) } }

        init(_ files: [(String, Int)] = [("a.txt", 5), ("Folder/b", 10)], works: Bool = true, change: @escaping @Sendable (FileMessage) -> FileMessage? = { $0 }) throws {
            from = try FilePasteTests.Rig(files, change: change)
            // Short, because of the socket.
            parent = URL(fileURLWithPath: "/tmp/gp-\(UInt32.random(in: 0 ... .max))")
            try FileManager.default.createDirectory(at: parent, withIntermediateDirectories: true)
            system = .init(keeper: { [removed] dir in
                { removed.with { $0.append(dir) }; for f in ["s", "m"] { try? FileManager.default.removeItem(atPath: dir + "/" + f) }; rmdir(dir) }
            }, mount: { [mounted] dir in mounted.with { $0.append(dir) }; return works }, read: { [look, reads] file in
                reads.with { $0.append(file) }
                while true { if let l = look.now { return l }; Thread.sleep(forTimeInterval: 0.01) }
            }, isMounted: { [lost] dir in !lost.now.contains(dir) }, parent: parent, whenSlow: {
                DispatchQueue.global().asyncAfter(deadline: .now() + 0.1, execute: $0)
            })
            mount = PasteMount(from.paste, mark: Data("a mark".utf8), system: system)
        }
        deinit { look.with { $0 = $0 ?? .mayNot }; mount.end(); try? FileManager.default.removeItem(at: parent) }

        func answer() async -> PasteMount.Answer { await withCheckedContinuation { c in mount.prepare(asking: { [asked] in asked.with { $0 += 1 } }) { c.resume(returning: $0) } } }
        func ready() async -> Bool { await answer() == .ready }
        var left: [String] { (try? FileManager.default.contentsOfDirectory(atPath: parent.path)) ?? [] }
    }

    @Test func thePathsAreInTheFolder() async throws {
        let r = try Rig()
        #expect(await r.ready())
        #expect(await r.ready(), "a second time it is there already")
        #expect(r.reads.now == [r.mounted.now[0] + "/m/" + PasteFolder.probe] && r.asked.now == 0, "read once, and nobody was asked")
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

    /// To macOS the folder is on the network, so it asks the person when Glide first reads there.
    @Test func nothingIsReadyBeforeGlideHasReadThere() async throws {
        let r = try Rig(), answers = FilesGoOnTests.Box([PasteMount.Answer]())
        r.look.with { $0 = nil }
        for _ in 0..<2 { r.mount.prepare(asking: { [asked = r.asked] in asked.with { $0 += 1 } }) { a in answers.with { $0.append(a) } } }
        try await FilesGoOnTests.eventually("the person hears of it") { r.asked.now == 2 }
        r.mount.prepare(asking: { [asked = r.asked] in asked.with { $0 += 1 } }) { a in answers.with { $0.append(a) } }
        #expect(r.asked.now == 3, "the next copy hears it at once")
        // One read at a time in the whole process, so another test's may come first.
        try await FilesGoOnTests.eventually("Glide reads there") { !r.reads.now.isEmpty }
        try await Task.sleep(nanoseconds: 200_000_000)
        #expect(answers.now.isEmpty && r.reads.now.count == 1 && r.asked.now == 3, "one question")
        r.look.with { $0 = .may }
        try await FilesGoOnTests.eventually("the answer") { answers.now == [.ready, .ready, .ready] }
    }

    @Test func aNoCanBecomeAYes() async throws {
        let r = try Rig()
        r.look.with { $0 = .mayNot }
        for _ in 0..<3 { #expect(await r.answer() == .notAllowed) }
        #expect(PasteMount.works && r.mounted.now.count == 1 && r.reads.now.count == 3, "macOS took the folder, and Glide looks each time")
        r.look.with { $0 = .may }
        #expect(await r.ready())
        // And the other way round.
        r.look.with { $0 = .mayNot }
        let no = FilesGoOnTests.Box(false)
        r.mount.recheck { no.with { $0 = true } }
        try await FilesGoOnTests.eventually("a paste notices") { no.now }
        r.mount.doubt()
        #expect(await r.answer() == .notAllowed)
    }

    @Test func aFolderThatCantBeReadGoes() async throws {
        let r = try Rig()
        r.look.with { $0 = .broken }
        #expect(await r.answer() == .refused)
        try await FilesGoOnTests.eventually("it goes") { r.removed.now.count == 1 && r.left.isEmpty }
        #expect(PasteMount.works)
        r.look.with { $0 = .may }
        #expect(await r.ready())
        #expect(r.mounted.now.count == 2)
    }

    /// Nobody is there to answer macOS, and the session ends.
    @Test func theEndDoesntWaitForTheAnswer() async throws {
        let r = try Rig()
        r.look.with { $0 = nil }
        async let a = r.answer()
        try await FilesGoOnTests.eventually("macOS asks") { r.asked.now == 1 }
        r.mount.end()
        #expect(await a == .over)
        try await FilesGoOnTests.eventually("nothing stays") { r.left.isEmpty }
        r.look.with { $0 = .broken }
        try await Task.sleep(nanoseconds: 100_000_000)
        #expect(PasteMount.works, "that says nothing about this Mac")
    }

    /// macOS gives the folder up when nobody answered for too long. Glide has to notice, or nothing can be pasted any more.
    @Test func aFolderThatMacOSGaveUpIsReplaced() async throws {
        let r = try Rig(), gone = FilesGoOnTests.Box(0)
        (r.mount.checks, r.mount.livesFor) = (0.05, 0)
        r.mount.gone = { gone.with { $0 += 1 } }
        #expect(await r.ready())
        try await Task.sleep(nanoseconds: 200_000_000)
        #expect(gone.now == 0)
        r.loseAll()
        try await FilesGoOnTests.eventually("it is noticed") { gone.now == 1 && r.left.isEmpty }
        #expect(await r.ready())
        #expect(r.mounted.now.count == 2)
        try await Task.sleep(nanoseconds: 200_000_000)
        #expect(gone.now == 1 && r.removed.now.count == 1, "the new one stays")
    }

    @Test(arguments: ["the next copy", "a paste", "a paste that can't read", "at once"]) func aFolderThatWentIsNoticedBy(_ how: String) async throws {
        let r = try Rig(), gone = FilesGoOnTests.Box(0)
        (r.mount.checks, r.mount.livesFor) = (how == "at once" ? 0.05 : 60, how == "at once" ? 60 : 0)
        r.mount.gone = { gone.with { $0 += 1 } }
        #expect(await r.ready())
        let clip = try #require(r.from.paste.current), old = r.mounted.now[0]
        switch how {
        case "the next copy":
            r.loseAll()
            #expect(await r.ready())
        case "a paste":
            r.loseAll()
            let path = try #require(try r.mount.files(clip, wait: 5).get().first).path
            #expect(r.mounted.now.count == 2 && path.hasPrefix(r.mounted.now[1] + "/m/"), "not a path to nowhere")
        case "a paste that can't read":
            r.look.with { $0 = .broken }
            r.mount.recheck { Issue.record("nobody said no") }
            try await FilesGoOnTests.eventually("it is noticed") { gone.now == 1 }
            r.look.with { $0 = .may }
            #expect(await r.ready())
        default:
            r.loseAll()
            try await FilesGoOnTests.eventually("it is noticed") { r.removed.now.count == 1 }
            try await Task.sleep(nanoseconds: 100_000_000)
            #expect(gone.now == 0 && r.mounted.now.count == 1, "this doesn't go on for ever")
            #expect(await r.ready(), "the next copy tries again")
        }
        #expect(r.mounted.now.count == 2)
        try await FilesGoOnTests.eventually("the old one goes") { r.removed.now == [old] }
    }

    /// The real read, on this Mac's own disk.
    @Test func whatTheReadSays() throws {
        let read = PasteMount.System.mac.read, f = "/tmp/gp-\(UInt32.random(in: 0 ... .max))"
        defer { unlink(f) }
        #expect(read(f) == .broken, "nothing is there")
        try PasteFolder.probeBytes.write(to: URL(fileURLWithPath: f))
        #expect(read(f) == .may)
        #expect(chmod(f, 0) == 0)
        #expect(getuid() == 0 || read(f) == .mayNot)
        #expect(chmod(f, 0o600) == 0)
        try Data("other".utf8).write(to: URL(fileURLWithPath: f))
        #expect(read(f) == .broken)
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
        PasteMount.tidy(.init(keeper: { [removed = r.removed] dir in { removed.with { $0.append(dir) } } }, mount: { _ in false }, read: { _ in .broken }, isMounted: { _ in false }, parent: r.parent))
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
