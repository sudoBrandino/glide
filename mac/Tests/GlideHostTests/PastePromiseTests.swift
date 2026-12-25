import AppKit
@testable import GlideCore
import Testing
@testable import glide_host

/// Files copied on another computer, on a pasteboard of this Mac (PROTOCOL.md §6.7, §6.8). Not the person's own one.
@Suite(.serialized) @MainActor struct PastePromiseTests {
    private let pb = NSPasteboard.withUniqueName()
    private final class Count { var n = 0 }

    private func read() -> [URL] { (pb.readObjects(forClasses: [NSURL.self], options: [.urlReadingFileURLsOnly: true]) as? [URL]) ?? [] }

    @Test func thePathsAreMadeWhenSomethingPastes() {
        defer { pb.releaseGlobally() }
        let asked = Count(), urls = [URL(fileURLWithPath: "/tmp/a b.txt"), URL(fileURLWithPath: "/tmp/Ordner ü")]
        let p = PastePromise(count: 2) { asked.n += 1; return urls }
        #expect(p.write(to: pb) == pb.changeCount)
        #expect(pb.types?.contains(.fileURL) == true && asked.n == 0, "looking at what is there fetches nothing")
        #expect(read().map(\.path) == urls.map(\.path))
        #expect(asked.n == 1, "once for all of them")
    }

    @Test func whatIsMissingLeavesTheRest() {
        defer { pb.releaseGlobally() }
        let p = PastePromise(count: 3) { [URL(fileURLWithPath: "/tmp/a")] }
        _ = p.write(to: pb)
        #expect(read().map(\.path) == ["/tmp/a"])
        let none = PastePromise(count: 3) { nil }
        _ = none.write(to: pb)
        #expect(read().isEmpty)
    }

    @Test func itIsNeverSentOnToAnotherComputer() {
        defer { pb.releaseGlobally() }
        let asked = Count(), p = PastePromise(count: 1) { asked.n += 1; return nil }
        _ = p.write(to: pb)
        for secrets in [false, true] {
            guard case .skipped = ClipboardPasteboard.read(pb, syncConcealed: secrets, files: true) else { Issue.record("it would be sent"); return }
        }
        #expect(asked.n == 0)
    }

    private func sync(on: Bool = true) -> ClipboardSync {
        ClipboardSync(peer: .host(formats: ClipboardData.capsText, maxBytes: 1000), on: on, privacyNegotiated: true, pasteboard: pb) { _ in }
    }
    private func wait(_ ok: () -> Bool) async throws -> Bool {
        for _ in 0..<300 { if ok() { return true }; try await Task.sleep(for: .milliseconds(10)) }
        return ok()
    }
    private var there: Bool { pb.types?.contains(ClipboardPasteboard.promisedType) == true }

    @Test func itGoesWithTheSync() async throws {
        defer { pb.releaseGlobally() }
        let s = sync()
        s.promise { PastePromise(count: 1) { nil } }
        #expect(try await wait { there })
        s.stop()
        #expect(!there)
        s.promise { PastePromise(count: 1) { nil } }
        try await Task.sleep(for: .milliseconds(100))
        #expect(!there, "it is over")
    }

    @Test func itGoesWhenTheOtherComputerHasSomethingElse() async throws {
        defer { pb.releaseGlobally() }
        let s = sync()
        s.promise { PastePromise(count: 1) { nil } }
        #expect(try await wait { there })
        s.promise { nil }
        #expect(try await wait { !there })
        s.stop()
    }

    /// After a paste that failed the files are put there again, but never over something that was copied here since.
    @Test func whatWasCopiedHereStays() async throws {
        defer { pb.releaseGlobally() }
        let s = sync()
        s.promise { PastePromise(count: 1) { nil } }
        #expect(try await wait { there })
        let before = pb.changeCount
        s.promise(again: true) { PastePromise(count: 1) { nil } }
        #expect(try await wait { there && pb.changeCount != before })
        pb.clearContents()
        pb.setString("mine", forType: .string)
        s.promise(again: true) { PastePromise(count: 1) { nil } }
        s.promise { nil }
        try await Task.sleep(for: .milliseconds(100))
        #expect(pb.string(forType: .string) == "mine")
        s.stop()
        #expect(pb.string(forType: .string) == "mine")
    }

    /// A connection that is only for files has no clipboard (§15.1).
    @Test func filesOnlyConnectionsPasteNothing() {
        let flags = FileMessage.capsReceive | FileMessage.capsPaste
        let folders = SessionFiles.Folders(alone: true, allowed: { true }, tell: { _, _ in })
        let alone = SessionFiles(sessionId: 0, viewerName: "test", config: HostFileConfig(), capsFlags: flags, folders: folders, send: { _, _ in }, backlog: { 0 })
        let screen = SessionFiles(sessionId: 0, viewerName: "test", config: HostFileConfig(), capsFlags: flags, send: { _, _ in }, backlog: { 0 })
        defer { alone.stop(); screen.stop() }
        #expect(alone.pasteHere == nil && screen.pasteHere != nil)
    }

    /// The viewer is lost while something here reads, and back in a new session (§6.9).
    @Test(arguments: ["after", "before", "ended here", "another viewer", "no files any more", "forgotten"]) func fromOneSessionToTheNext(_ how: String) async throws {
        let there = PasteGoesOnTests.Sender([1_000_000]), key = Data((0..<32).map { _ in UInt8.random(in: 0...255) })
        there.stopsAfter = 300_000
        func session(_ flags: UInt32 = FileMessage.capsReceive | FileMessage.capsPaste, _ who: Data? = nil) -> SessionFiles {
            let s = SessionFiles(sessionId: 0, viewerName: "test", config: HostFileConfig(), peer: FilePeer(key: who ?? key), capsFlags: flags,
                                 send: { m, sent in there.handle(m); sent?() }, backlog: { 0 })
            there.connect { [weak s] m in s?.handle(m) }
            return s
        }
        let old = session(), p = try #require(old.pasteHere?.paste)
        p.movesFor = 60
        #expect(old.capsFlags & FileMessage.capsPasteResume != 0)
        there.announce(1)
        try await FilesGoOnTests.eventually("it is announced") { p.current != nil }
        let l = try p.listing(gen: p.current!.gen, clip: 1).get(), got = PasteGoesOnTests.inBackground(p.reader(l, item: 0)!)
        try await FilesGoOnTests.eventually("a part of it is there") { p.progress.first?.done == 300_000 }
        there.cut()
        there.stopsAfter = .max
        if how != "before" { old.stop(lost: how != "ended here") }
        if how == "forgotten" { SessionFiles.forgetKept(FilePeer(key: key)) }
        let new = session(how == "no files any more" ? 0 : FileMessage.capsReceive | FileMessage.capsPaste, how == "another viewer" ? Data(count: 32) : nil)
        if how == "before" { old.stop(lost: true) }
        let id = FileMessage.hostFetchIdBit | 1
        new.handle(.resume(id: id, offer: there.listing(1).fingerprint, index: 0, offset: 0))
        try await FilesGoOnTests.eventually("it answers") { there.all().contains { if case .resumeAt(id, _, _, 0, 0) = $0 { true } else { false } } }
        let goesOn = how == "after" || how == "before"
        #expect(there.all().contains(.resumeAt(id: id, status: goesOn ? 0 : FileStatus.nothing, detail: "", index: 0, offset: 0)))
        if goesOn { #expect(try await PasteGoesOnTests.done(got).get() == there.files[0]) }
        new.stop()
        SessionFiles.forgetKept(FilePeer(key: key))
        if !goesOn { #expect(try await PasteGoesOnTests.failed(got) == .lost) }
    }
}
