import AppKit
@testable import GlideCore
import Testing
@testable import glide_host

extension ClipboardHolderTests {
    /// Files copied on another computer, on a private pasteboard of this Mac (PROTOCOL.md §6.7, §6.8).
    @Suite @MainActor struct PastePromiseTests {
        private let pb = NSPasteboard.withUniqueName()
    }
}

extension ClipboardHolderTests.PastePromiseTests {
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

    /// It refuses the path of a file that Glide may not read, and whoever pastes hears nothing.
    @Test(arguments: ["taken", "not taken", "not there"]) func whetherThePasteboardTookIt(_ how: String) async throws {
        defer { pb.releaseGlobally() }
        let lost = Count(), p = PastePromise(count: 2, lost: { lost.n += 1 }) { [URL(fileURLWithPath: "/tmp/a"), URL(fileURLWithPath: "/tmp/b")] }
        if how == "not taken" { p.set = { _, _ in false } }
        if how == "not there" { p.set = { _, _ in true } }
        _ = p.write(to: pb)
        try await Task.sleep(for: .milliseconds(500))
        #expect(lost.n == 0, "nobody pasted")
        #expect(read().count == (how == "taken" ? 2 : 0))
        if how != "taken" { #expect(try await wait { lost.n == 1 }) }
        _ = read()
        try await Task.sleep(for: .milliseconds(500))
        #expect(lost.n == (how == "taken" ? 0 : 1), "once")
    }

    /// Everything from the copy there to the promise here, with macOS's part made up.
    @MainActor private final class Here {
        let rig: PasteMountTests.Rig, here: PasteHere, sync: ClipboardSync, mount: PasteMount
        let told = FilesGoOnTests.Box([FilePaste.Event]()), notified = FilesGoOnTests.Box([String]())
        let timers = FilesGoOnTests.Box([@Sendable () -> Void]())

        init(_ end: FilePaste.End, _ look: PasteMount.Look?, _ sync: ClipboardSync) throws {
            rig = try PasteMountTests.Rig()
            rig.look.with { $0 = look }
            self.sync = sync
            var system = rig.system
            system.whenSlow = { [timers] ask in timers.with { $0.append(ask) } }
            var made: PasteMount?
            here = PasteHere(end, limits: FileLimits(), mount: {
                let m = PasteMount($0, mark: Data(), system: system)
                (m.checks, m.livesFor) = (0.05, 0)
                made = m
                return m
            }, notify: { [notified] t in notified.with { $0.append(t) } }) { [told] e in told.with { $0.append(e) } }
            mount = try #require(made)
            here.paste.turn(on: true)
            rig.from.host.send = { [weak here, weak host = rig.from.host] m, _ in
                here?.paste.handle(m)
                if case let .clipListing(clip, _, _, _, _) = m { host?.listingSent(clip) }
            }
            _ = here.paste.connected { [host = rig.from.host] m in host.handle(m) }
            here.paste.setCaps(FileMessage.capsReceive | FileMessage.capsSend | FileMessage.capsPaste | FileMessage.capsClip)
            here.sync = sync
        }
        func copy() { rig.from.host.announce([rig.from.dir.appendingPathComponent("a.txt")]) }
        /// Join the pending read last, so the copy's answer reaches the main queue before ours.
        func answer(_ look: PasteMount.Look) async -> PasteMount.Answer {
            await withCheckedContinuation { c in
                mount.prepare { a in DispatchQueue.main.async { c.resume(returning: a) } }
                rig.look.with { $0 = look }
            }
        }
        func end() { rig.look.with { $0 = $0 ?? .mayNot }; here.end(); sync.stop() }
        var texts: [String] { told.now.compactMap { switch $0 { case let .failed(t), let .info(t): t; default: nil } } }
    }

    @Test(arguments: [FilePaste.End.viewer, .host]) func whileMacOSAsksNothingIsPromised(_ end: FilePaste.End) async throws {
        defer { pb.releaseGlobally() }
        let h = try Here(end, nil, sync())
        defer { h.end() }
        h.copy()
        try #require(try await wait { h.timers.now.count == 1 })
        h.timers.now[0]()
        #expect(try await wait { h.texts == [PasteHere.Trouble.asking.text(end)] })
        #expect(!there)
        h.copy()
        try await Task.sleep(for: .milliseconds(200))
        #expect(!there && h.texts.count == 1, "said once")
        #expect(h.notified.now == (end == .host ? h.texts : []))
        h.rig.look.with { $0 = .may }
        #expect(try await wait { there }, "as soon as it is allowed")
    }

    /// The folder is ready before the timer would report a permission prompt.
    @Test func aLocalCopyDuringTheFirstFolderCheckStays() async throws {
        defer { pb.releaseGlobally() }
        let h = try Here(.viewer, nil, sync())
        defer { h.end() }
        h.copy()
        try #require(try await wait { h.timers.now.count == 1 })
        pb.clearContents()
        pb.setString("mine", forType: .string)
        #expect(await h.answer(.may) == .ready)
        try await ViewerClipboardTests.settle()
        #expect(pb.string(forType: .string) == "mine" && !there)
    }

    /// Also if the connection comes back meanwhile, and the same files are asked about once more.
    @Test(arguments: [false, true]) func whatIsCopiedHereWhileMacOSAsksStays(_ reconnected: Bool) async throws {
        defer { pb.releaseGlobally() }
        let h = try Here(.viewer, nil, sync())
        defer { h.end() }
        h.copy()
        try #require(try await wait { h.timers.now.count == 1 })
        h.timers.now[0]()
        #expect(try await wait { !h.texts.isEmpty })
        pb.clearContents()
        pb.setString("mine", forType: .string)
        let next = sync()
        defer { next.stop() }
        if reconnected {
            h.sync.stop()
            h.here.sync = next
            try await Task.sleep(for: .milliseconds(100))
        }
        h.rig.look.with { $0 = .may }
        try await Task.sleep(for: .milliseconds(300))
        #expect(pb.string(forType: .string) == "mine")
    }

    @Test func afterANoItIsSaidOnceUntilItIsAllowed() async throws {
        defer { pb.releaseGlobally() }
        let h = try Here(.viewer, nil, sync())
        defer { h.end() }
        let denied = [PasteHere.Trouble.notAllowed.text(.viewer)]
        for c in 1...3 {
            h.copy()
            try #require(try await wait { h.timers.now.count == c })
            #expect(await h.answer(.mayNot) == .notAllowed)
            h.rig.look.with { $0 = nil }
            #expect(h.texts == denied)
            #expect(!there)
        }
        h.copy()
        try #require(try await wait { h.timers.now.count == 4 })
        h.timers.now[2]()  // The third read's time is up, but the fourth only just began.
        #expect(await h.answer(.may) == .ready)
        #expect(try await wait { there }, "without a new session")
        #expect(h.texts == denied)
        #expect(h.rig.reads.now.count == 4)
        h.rig.look.with { $0 = .mayNot }
        _ = read()
        #expect(try await wait { !there && h.texts == denied + denied }, "a new denial after success is reported")
    }

    @Test func aLateNoCannotTakeBackANewerCopy() async throws {
        defer { pb.releaseGlobally() }
        let h = try Here(.viewer, nil, sync())
        defer { h.end() }
        h.copy()
        try #require(try await wait { h.timers.now.count == 1 })
        #expect(await h.answer(.mayNot) == .notAllowed)
        h.rig.look.with { $0 = nil }
        // The read finishes, but the first waiter holds up delivery to PasteHere.
        let held = FilesGoOnTests.Box(false), resume = DispatchSemaphore(value: 0)
        defer { resume.signal() }
        h.mount.prepare { _ in
            held.with { $0 = true }
            _ = resume.wait(timeout: .now() + 10)
        }
        h.copy()
        await withCheckedContinuation { c in h.here.paste.flush { DispatchQueue.main.async { c.resume() } } }
        async let late = h.answer(.mayNot)
        try #require(try await wait { held.now })
        h.rig.look.with { $0 = .may }
        h.copy()
        try #require(try await wait { there })
        resume.signal()
        let answer = await late
        #expect(answer == .notAllowed)
        #expect(h.texts == [PasteHere.Trouble.notAllowed.text(.viewer)])
        #expect(there)
    }

    /// Allowed, promised, and then not any more.
    @Test func whenItIsNoLongerAllowedAPasteSaysSo() async throws {
        defer { pb.releaseGlobally() }
        let h = try Here(.viewer, .may, sync())
        defer { h.end() }
        h.copy()
        #expect(try await wait { there })
        h.rig.look.with { $0 = .mayNot }
        _ = read()
        #expect(try await wait { h.texts == [PasteHere.Trouble.notAllowed.text(.viewer)] && !there })
    }

    /// The pasteboard keeps the paths it got, and they lead nowhere once macOS gave the folder up.
    @Test(arguments: [false, true]) func whenTheFolderGoesTheFilesAreOfferedAgain(_ mine: Bool) async throws {
        defer { pb.releaseGlobally() }
        let h = try Here(.viewer, .may, sync())
        defer { h.end() }
        h.copy()
        #expect(try await wait { there })
        let before = try #require(read().first?.path)
        #expect(before.hasPrefix(h.rig.mounted.now[0]))
        if mine {
            pb.clearContents()
            pb.setString("mine", forType: .string)
        }
        let n = pb.changeCount
        h.rig.loseAll()
        #expect(try await wait { h.rig.mounted.now.count == 2 })
        if mine {
            try await Task.sleep(for: .milliseconds(300))
            #expect(pb.string(forType: .string) == "mine" && pb.changeCount == n)
        } else {
            #expect(try await wait { pb.changeCount != n && there })
            #expect(try #require(read().first?.path).hasPrefix(h.rig.mounted.now[1]))
        }
    }

    /// The other computer of a session, whose clipboard ends up on `mac`.
    private func end(_ e: FilePaste.End, on: Bool = true, receive: Bool = true) -> ViewerClipboardTests.End {
        .init(e == .host ? .viewer(id: 1) : .host(formats: ViewerClipboardTests.all, maxBytes: 1000), on: on, switches: true, secrets: true, receive: receive)
    }
    private func isEmpty(_ pb: NSPasteboard) -> Bool { pb.types?.isEmpty != false }
    private func offered(_ pb: NSPasteboard) -> Bool { pb.types?.contains(ClipboardPasteboard.promisedType) == true }

    /// ⌘V would paste it as if it was what was copied on the other computer.
    @Test(arguments: [(FilePaste.End.viewer, nil), (.host, nil), (.viewer, .mayNot), (.host, .mayNot), (.host, .broken)] as [(FilePaste.End, PasteMount.Look?)])
    func whatWasHereBeforeGoesWhenTheFilesCantBePasted(_ e: FilePaste.End, _ look: PasteMount.Look?) async throws {
        let mac = end(e), h = try Here(e, look, mac.sync)
        defer { h.end(); mac.close(); pb.releaseGlobally() }
        try await ViewerClipboardTests.settle()
        if e == .viewer {
            mac.pasteboard.clearContents()
            mac.pasteboard.setData(Data("a picture".utf8), forType: .png)
            try await ViewerClipboardTests.settle()
        }
        #expect(!isEmpty(mac.pasteboard))
        let sent = mac.sent.count
        h.copy()
        if look == nil {
            try #require(try await wait { h.timers.now.count == 1 })
            #expect(!isEmpty(mac.pasteboard), "it may still be quick")
            h.timers.now[0]()
        }
        #expect(try await wait { isEmpty(mac.pasteboard) && h.texts.count == 1 })
        try await ViewerClipboardTests.settle()
        #expect(mac.sent.count == sent && mac.files.isEmpty, "the other computer keeps its clipboard")
        h.rig.look.with { $0 = .may }
        if look != nil { h.copy() }
        #expect(try await wait { offered(mac.pasteboard) }, "as soon as it works")
    }

    /// `early`: before Glide knows that macOS asks.
    @Test(arguments: [true, false], [PasteMount.Look.may, .mayNot]) func whatIsCopiedHereLaterStays(_ early: Bool, _ look: PasteMount.Look) async throws {
        let mac = end(.host), h = try Here(.host, nil, mac.sync)
        defer { h.end(); mac.close(); pb.releaseGlobally() }
        try await ViewerClipboardTests.settle()
        h.copy()
        try #require(try await wait { h.timers.now.count == 1 })
        if early { mac.copy("mine") }
        h.timers.now[0]()
        #expect(try await wait { h.texts.count == 1 })
        if !early {
            #expect(try await wait { isEmpty(mac.pasteboard) })
            mac.copy("mine")
        }
        #expect(try await ViewerClipboardTests.wait { mac.sent.map(\.text) == ["mine"] }, "and it goes to the other computer")
        #expect(await h.answer(look) == (look == .may ? .ready : .notAllowed))
        try await ViewerClipboardTests.settle()
        #expect(mac.text == "mine" && mac.sent.count == 1)
    }

    /// The other computer has the files now, not what this Mac sent before.
    @Test func whatWasSentBeforeCountsAsReplaced() async throws {
        let mac = end(.host), h = try Here(.host, .mayNot, mac.sync)
        defer { h.end(); mac.close(); pb.releaseGlobally() }
        try await ViewerClipboardTests.settle()
        mac.copy("again")
        #expect(try await ViewerClipboardTests.wait { mac.sent.count == 1 })
        h.copy()
        #expect(try await wait { isEmpty(mac.pasteboard) })
        mac.copy("again")
        #expect(try await ViewerClipboardTests.wait { mac.sent.count == 2 }, "a new copy, although it is the same text")
        mac.copy("hunter2", concealed: true)
        #expect(try await ViewerClipboardTests.wait { mac.sent.count == 3 })
        h.copy()
        #expect(try await wait { isEmpty(mac.pasteboard) })
        try await ViewerClipboardTests.settle()
        #expect(mac.sent.count == 3 && mac.sent.last?.privacy == .concealed, "no clear: it would take the files off the other clipboard")
        mac.copyFiles("a.txt")
        #expect(try await ViewerClipboardTests.wait { mac.files == ["a.txt"] })
        h.copy()
        #expect(try await ViewerClipboardTests.wait { mac.files == ["a.txt", "gone"] && isEmpty(mac.pasteboard) })
    }

    /// Without files copied there, nothing here is older than they are.
    @Test(arguments: ["something else there", "session over"]) func withoutTheirFilesNothingHereGoes(_ how: String) async throws {
        let mac = end(.host), h = try Here(.host, nil, mac.sync)
        defer { h.end(); mac.close(); pb.releaseGlobally() }
        try await ViewerClipboardTests.settle()
        let before = try #require(mac.text), n = mac.pasteboard.changeCount
        h.copy()
        try #require(try await wait { h.timers.now.count == 1 })
        if how == "session over" { h.here.paste.disconnected() } else { h.rig.from.host.withdraw() }
        #expect(try await wait { h.here.paste.current == nil })
        h.timers.now[0]()
        h.rig.look.with { $0 = .mayNot }
        try await ViewerClipboardTests.settle()
        #expect(mac.text == before && mac.pasteboard.changeCount == n && h.texts.isEmpty && mac.sent.isEmpty)
    }

    @Test(arguments: [true, false]) func withoutSyncNothingHereGoes(_ on: Bool) async throws {
        let mac = end(.host, on: on, receive: !on), h = try Here(.host, .mayNot, mac.sync)
        defer { h.end(); mac.close(); pb.releaseGlobally() }
        try await ViewerClipboardTests.settle()
        let before = try #require(mac.text)
        h.copy()
        #expect(try await wait { h.texts.count == 1 })
        try await ViewerClipboardTests.settle()
        #expect(mac.text == before && mac.sent.isEmpty)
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
