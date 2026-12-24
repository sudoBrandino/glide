import Foundation
@testable import GlideCore
import Testing

/// The model of the file window (PROTOCOL.md §15), against a host that numbers what it lists.
@Suite struct FileBrowserTests {
    /// A computer with some folders. A path that ends with "/" is a folder.
    final class Host {
        var paths = ["Home/", "Home/Bilder/", "Home/Bilder/alt/", "Home/Bilder/a.jpg", "Home/z.txt", "Home/b10.txt", "Home/b9.txt", "D:/", "D:/film.mkv"]
        var ids: [UInt32: String] = [:]
        private var last: UInt32 = 0
        var asked: [FolderMessage] = []
        var status: [String: UInt8] = [:]
        /// Entries in one part of a listing.
        var part = 2
        /// Answers wait until `answer`.
        var held = false
        private var waiting: [FolderMessage] = []
        weak var b: FileBrowser?

        func id(_ path: String) -> UInt32 { last += 1; ids[last] = path; return last }
        /// A new connection: the numbers start again.
        func restart() { ids = [:]; last = 0 }
        func on(_ m: FolderMessage) { asked.append(m); if held { waiting.append(m) } else { reply(m) } }
        func answer() { let w = waiting; waiting = []; w.forEach(reply) }

        private func reply(_ m: FolderMessage) {
            switch m {
            case let .open(r, folder, _):
                let of = folder == FolderMessage.start ? "" : ids[folder]
                guard let of, folder == FolderMessage.start || paths.contains(of) else { return tell(.listing(request: r, status: FileStatus.nothing, detail: "", more: false, entries: [])) }
                if let s = status[of] { return tell(.listing(request: r, status: s, detail: "", more: false, entries: [])) }
                var e: [FolderEntry] = []
                for p in paths where p.hasPrefix(of) && p != of {
                    let rest = p.dropFirst(of.count), isDir = rest.hasSuffix("/"), name = isDir ? rest.dropLast() : rest
                    if name.contains("/") { continue }
                    e.append(.init(id: id(p), kind: of.isEmpty ? .start : isDir ? .folder : .file, size: UInt64(p.count), mtimeMs: Int64(e.count), name: String(name)))
                }
                repeat {
                    let now = Array(e.prefix(part))
                    e.removeFirst(now.count)
                    tell(.listing(request: r, status: FileStatus.ok, detail: "", more: !e.isEmpty, entries: now))
                } while !e.isEmpty
            case let .get(r, _): tell(.result(request: r, status: FileStatus.ok, detail: "", id: FileMessage.hostIdBit | 7))
            case let .new(r, folder, name):
                let p = ids[folder]! + name + "/"
                paths.append(p)
                tell(.result(request: r, status: FileStatus.ok, detail: "", id: id(p)))
            default: break
            }
        }
        private func tell(_ m: FolderMessage) { b?.handle(m) }
    }

    static func pair() -> (Host, FileBrowser) {
        let h = Host(), b = FileBrowser(peer: "PC")
        h.b = b
        b.connected(h.on)
        return (h, b)
    }

    static func names(_ b: FileBrowser) -> [String] { b.entries.map(\.name) }
    static func way(_ b: FileBrowser) -> [String] { b.path.map(\.name) }
    static func open(_ b: FileBrowser, _ name: String) throws { b.open(try #require(b.entries.first { $0.name == name })) }

    @Test func startsInTheFirstPlaceAndGoesAround() throws {
        let (_, b) = Self.pair()
        #expect(b.places.map(\.name) == ["Home", "D:"])
        #expect(Self.way(b) == ["Home"] && !b.loading && b.problem == nil)
        #expect(Self.names(b) == ["Bilder", "b9.txt", "b10.txt", "z.txt"], "folders first, numbers as numbers")
        #expect(!b.canGoUp && !b.canGoBack)
        try Self.open(b, "Bilder")
        #expect(Self.names(b) == ["alt", "a.jpg"] && b.canGoUp && b.canGoBack)
        try Self.open(b, "alt")
        #expect(b.entries.isEmpty && b.problem == nil)
        b.open(step: 0)
        #expect(Self.way(b) == ["Home"])
        b.goBack()
        #expect(Self.way(b) == ["Home", "Bilder", "alt"])
        b.goBack(); b.goForward()
        #expect(Self.way(b) == ["Home", "Bilder", "alt"] && b.canGoForward)
        b.goUp()
        #expect(Self.way(b) == ["Home", "Bilder"] && !b.canGoForward, "a new way ends the old one's future")
        b.open(b.places[1])
        #expect(Self.way(b) == ["D:"] && Self.names(b) == ["film.mkv"])
        b.open(b.entries[0])
        #expect(Self.way(b) == ["D:"], "a file isn't opened")
    }

    @Test func answersForAFolderThatWasLeftAreIgnored() throws {
        let (h, b) = Self.pair()
        h.held = true
        try Self.open(b, "Bilder")
        #expect(b.loading && b.entries.isEmpty)
        b.goBack()
        h.answer()
        #expect(Self.way(b) == ["Home"] && Self.names(b).count == 4 && !b.loading)
    }

    @Test func aNewConnectionFindsTheFolderByItsNames() throws {
        let (h, b) = Self.pair()
        try Self.open(b, "Bilder"); try Self.open(b, "alt")
        b.goBack()
        b.disconnected("Connection lost")
        #expect(b.problem == "Connection lost" && b.folder == nil && b.putting() == nil)
        #expect(Self.way(b) == ["Home", "Bilder"], "still says where it was")
        // The numbers mean other things now.
        h.restart(); h.paths.insert("Archiv/", at: 0)
        let before = h.asked.count
        b.connected(h.on)
        #expect(Self.way(b) == ["Home", "Bilder"] && Self.names(b) == ["alt", "a.jpg"] && b.problem == nil)
        #expect(h.asked.count == before + 3, "the places, Home, Bilder")
        b.goForward()
        #expect(Self.way(b) == ["Home", "Bilder", "alt"], "also what was looked at before")
        // It is gone by the next time: the folder that it was in.
        h.paths.removeAll { $0.hasPrefix("Home/Bilder/alt") }
        b.disconnected(""); h.restart(); b.connected(h.on)
        #expect(Self.way(b) == ["Home", "Bilder"] && Self.names(b) == ["a.jpg"])
    }

    @Test func forgottenNumbersAreLookedUpOnce() throws {
        let (h, b) = Self.pair()
        try Self.open(b, "Bilder")
        h.ids = [:]
        b.reload()
        #expect(Self.way(b) == ["Home", "Bilder"] && Self.names(b) == ["alt", "a.jpg"] && b.problem == nil)
        // A host that never knows its own numbers isn't asked for ever.
        h.status["Home/Bilder/"] = FileStatus.nothing
        let before = h.asked.count
        b.reload()
        #expect(b.problem?.contains("isn't there") == true && !b.loading && h.asked.count == before + 4)
        #expect(Self.way(b) == ["Home", "Bilder"])
    }

    @Test func aLockedComputerIsAskedAgainForTheSameFolder() throws {
        let (h, b) = Self.pair()
        try Self.open(b, "Bilder")
        b.disconnected(""); h.restart()
        h.status[""] = FileStatus.later
        b.connected(h.on)
        #expect(b.problem == "not now" && Self.way(b) == ["Home", "Bilder"] && b.entries.isEmpty)
        h.status = [:]
        b.reload()
        #expect(b.problem == nil && Self.names(b) == ["alt", "a.jpg"])
        h.status["Home/"] = FileStatus.noAccess
        b.goUp()
        #expect(b.problem?.contains("PC") == true && b.folder == nil)
    }

    @Test func downloadsOnlyWhatIsShownIntoTheChosenFolder() throws {
        let (h, b) = Self.pair()
        var got: [(UInt32, URL)] = [], notes: [String] = []
        // Whoever takes the files knows before the question is sent: the answer may come before `get` returns.
        b.onGetting = { r, d in got.append((r, d.dir)); #expect(d.only == .init([("z.txt", false)]) && !h.asked.contains { if case .get(r, _) = $0 { true } else { false } }) }
        b.onNote = { notes.append($0) }
        let dir = URL(fileURLWithPath: "/tmp/x"), file = try #require(b.entries.first { $0.name == "z.txt" })
        b.get([file.id, 9999], into: dir)
        #expect(h.asked.last == .get(request: 3, ids: [file.id]))
        #expect(got.count == 1 && got[0].0 == 3 && got[0].1 == dir && notes.isEmpty)
        let before = h.asked.count
        b.get([9999], into: dir)
        #expect(h.asked.count == before)
        // Refused, and with something left out.
        h.held = true
        b.get([file.id], into: dir)
        b.handle(.result(request: 4, status: FileStatus.later, detail: "The other computer is locked", id: 0))
        #expect(notes == ["Not downloaded: The other computer is locked"])
        b.handle(.result(request: 4, status: FileStatus.ok, detail: "2 files left out", id: 5))
        #expect(notes.count == 1, "answered once")
    }

    @Test func putsAndNewFoldersGoIntoTheOpenFolder() throws {
        let (h, b) = Self.pair()
        try Self.open(b, "Bilder")
        let folder = try #require(b.folder)
        let put = try #require(b.putting())
        put(12)
        guard case let .put(_, f, t) = h.asked.last else { Issue.record("\(h.asked)"); return }
        #expect(f == folder && t == 12)
        var made: UInt32?
        b.onMade = { made = $0 }
        b.makeFolder("  Neu ")
        #expect(Self.names(b) == ["alt", "Neu", "a.jpg"])
        #expect(made == nil || b.entries.first { $0.id == made }?.name == "Neu")
        let before = h.asked.count
        b.makeFolder("  ")
        #expect(h.asked.count == before)
    }

    @Test func ordersAndALargeFolder() throws {
        let (h, b) = Self.pair()
        b.sort(by: .name, ascending: false)
        #expect(Self.names(b) == ["Bilder", "z.txt", "b10.txt", "b9.txt"])
        b.sort(by: .size, ascending: true)
        #expect(Self.names(b) == ["Bilder", "z.txt", "b9.txt", "b10.txt"])
        b.sort(by: .date, ascending: false)
        #expect(Self.names(b) == ["Bilder", "b9.txt", "b10.txt", "z.txt"])
        // Stopped at the host's limit: what came counts.
        h.held = true
        b.reload()
        guard case let .open(r, _, _) = h.asked.last else { return }
        b.handle(.listing(request: r, status: FileStatus.ok, detail: "", more: true, entries: [.init(id: 90, kind: .file, size: 1, mtimeMs: 0, name: "1")]))
        #expect(b.entries.count == 1 && b.loading)
        b.handle(.listing(request: r, status: FileStatus.tooLarge, detail: "", more: false, entries: []))
        #expect(b.entries.count == 1 && !b.loading && b.cutShort && b.problem == nil)
    }

    /// The names are cleaned once, when they arrive: what is shown is what a download saves, and what it is checked by.
    @Test func aNameIsShownAsItWouldBeSaved() throws {
        let (h, b) = Self.pair()
        h.held = true
        b.reload()
        guard case let .open(r, _, _) = h.asked.last else { return }
        let bad = "invoice\u{202E}fdp.exe"
        b.handle(.listing(request: r, status: FileStatus.ok, detail: "", more: false, entries: [
            .init(id: 90, kind: .file, size: 1, mtimeMs: 0, name: bad), .init(id: 91, kind: .folder, size: 0, mtimeMs: 0, name: "a\u{200B}b "),
        ]))
        #expect(Self.names(b) == ["a_b", "invoice_fdp.exe"])
        #expect(b.entries.map(\.name) == ["a\u{200B}b ", bad].map(FileNames.sanitizeComponent))
        b.onGetting = { _, d in #expect(d.only == .init([("invoice_fdp.exe", false), ("a_b", true)])) }
        b.get([90, 91], into: URL(fileURLWithPath: "/tmp/x"))
        b.open(b.entries[0])
        #expect(Self.way(b) == ["Home", "a_b"])
        #expect(FolderEntry(id: 1, kind: .start, size: 0, mtimeMs: 0, name: "Win\u{202E}dows (C:)").named.name == "Win dows (C:)")
    }

    /// A host that lists without end fills no memory, and a large folder doesn't stop the window.
    /// On the main thread, as in the app: a sorted list comes in there, so never while a part of the listing is taken in.
    @Test @MainActor func aFolderWithoutEnd() async throws {
        let (h, b) = Self.pair()
        h.held = true
        b.reload()
        guard case let .open(r, _, _) = h.asked.last else { return }
        var shown = 0
        b.onChange = { shown += 1 }
        for p in 0 ..< 110 {
            b.handle(.listing(request: r, status: FileStatus.ok, detail: "", more: true, entries: (0 ..< 1000).map { i in
                .init(id: UInt32(1000 + p * 1000 + i), kind: .file, size: 1, mtimeMs: 0, name: "\((p * 1000 + i) * 7919 % 1_000_003)")
            }))
        }
        #expect(!b.entries.isEmpty && b.entries.count <= FileBrowser.sortedHere, "the first ones at once")
        // Sorted anew meanwhile, by what the person clicks.
        b.sort(by: .name, ascending: false)
        let end = Date() + 300  // only against hanging: a busy Mac needs minutes
        while b.loading, Date() < end { try await Task.sleep(nanoseconds: 5_000_000) }
        #expect(!b.loading, "all of them")
        #expect(b.entries.count == FileBrowser.entriesMax && b.cutShort)
        #expect(b.entries.first?.name == "999997" || Int(b.entries[0].name)! > Int(b.entries[1].name)!)
        #expect(shown < 20)
        b.handle(.listing(request: r, status: FileStatus.ok, detail: "", more: false, entries: []))
        #expect(b.entries.count == FileBrowser.entriesMax)
    }

    // MARK: The transfers

    /// What the window does before and `FilesLink` after the host's answer.
    private static func expect(_ v: ViewerFiles, _ id: UInt32, into dir: URL, only: FileTransferEngine.Asked, done: @escaping FileBrowser.Got = { _ in }) {
        v.want(id & 0xFF, into: dir, only: only, done: done)
        v.heard(.result(request: id & 0xFF, status: FileStatus.ok, detail: "", id: id))
    }

    typealias Rig = FilesGoOnTests.Rig
    /// `Rig.files`.
    static let all = FileTransferEngine.Asked([("first.bin", false), ("folder", true)])

    /// A host that offers something else than what was picked gets nothing into the chosen folder, or anywhere.
    @Test func onlyWhatWasAskedForArrivesInTheChosenFolder() async throws {
        for (i, asked) in [[("first.bin", false)], [("first.bin", false), ("folder", false)], [("first.bin", true), ("folder", true)], [("other", false)], []].enumerated() {
            let r = try Rig()
            let s = r.connect(.never), ended = FilesGoOnTests.Box(0)
            Self.expect(s.viewer, FileMessage.hostIdBit | 1, into: r.url("chosen"), only: .init(asked)) { u in if u == nil { ended.with { $0 += 1 } } }
            r.send(s, false)
            try await r.says("refused") { if case let .failed(why) = $0 { why.contains("asked for") } else { false } }
            #expect(ended.now == 1 && r.names("chosen").isEmpty && r.names("viewer").isEmpty, "case \(i)")
            await r.hangUp(s, lost: false)
        }
        let one = FileTransferEngine.Asked([("a:b", false), ("d", true)])
        #expect(one.covers([["a_b"]]), "by the name that it gets here")
        #expect(!one.covers([["a_b"], ["a_b"]]), "each file once: more would get names of their own")
        #expect(one.covers([["d", "x"], ["d", "x"], ["d", "y", "z"], ["a_b"]]), "a folder with whatever is in it")
        #expect(!one.covers([["d"]]) && !one.covers([["a_b", "x"]]) && !one.covers([["e", "x"]]))
        #expect(FileTransferEngine.Asked([("a:b", false), ("a?b", false)]).covers([["a_b"], ["a_b"]]), "two that look the same")
    }

    @Test func aDownloadGoesIntoTheChosenFolderAlsoAfterALostConnection() async throws {
        let r = try Rig()
        let s = r.connect(.after(1 << 20))
        let saved = FilesGoOnTests.Box([[URL]?]())
        Self.expect(s.viewer, FileMessage.hostIdBit | 1, into: r.url("chosen"), only: Self.all) { u in saved.with { $0.append(u) } }
        r.send(s, false)
        try await r.lose(s)
        #expect(r.halfFiles("chosen") == 1 && r.names("viewer").isEmpty)
        let again = r.connect(.never)
        try await r.done(false)
        #expect(r.arrived("chosen") && r.names("viewer").isEmpty)
        try await FilesGoOnTests.eventually("who asked is told") { saved.now.count == 1 }
        #expect(saved.now[0]?.map(\.lastPathComponent) == ["first.bin", "folder"])
        // Only that one: the next goes where received files always go.
        r.send(again, false)
        try await r.done(false)
        #expect(r.arrived("viewer") && r.names("chosen").count == 2)
        await r.hangUp(again, lost: false)
    }

    @Test func onlyTheHostsNumbersNameADownload() async throws {
        let r = try Rig()
        let s = r.connect(.never)
        Self.expect(s.viewer, 0, into: r.url("chosen"), only: Self.all); Self.expect(s.viewer, 1, into: r.url("chosen"), only: Self.all)
        #expect(s.viewer.engine.queue.sync { s.viewer.engine.places.isEmpty })
        // One whose offer never comes ends with the connection.
        let ended = FilesGoOnTests.Box(0)
        Self.expect(s.viewer, FileMessage.hostIdBit | 9, into: r.url("chosen"), only: Self.all) { u in if u == nil { ended.with { $0 += 1 } } }
        // The same for a question that was never answered, and at once for one that was refused.
        s.viewer.want(200, into: r.url("chosen"), only: Self.all) { u in if u == nil { ended.with { $0 += 10 } } }
        s.viewer.want(201, into: r.url("chosen"), only: Self.all) { u in if u == nil { ended.with { $0 += 100 } } }
        s.viewer.heard(.result(request: 201, status: FileStatus.later, detail: "locked", id: 5))
        s.viewer.engine.queue.sync {}
        #expect(ended.now == 100)
        await r.hangUp(s, lost: false)
        #expect(ended.now == 111)
    }

    /// The offer comes right after the answer. The main thread shows it when it gets to that, here never.
    @Test func aBusyWindowDoesntChangeWhereADownloadGoes() async throws {
        let r = try Rig()
        let s = r.connect(.never), saved = FilesGoOnTests.Box([[URL]?]())
        let b = FileBrowser(peer: "PC")
        b.onGetting = { [weak s] request, d in s?.viewer.want(request, into: d.dir, only: d.only, done: d.done) }
        b.connected { m in
            guard case let .get(request, _) = m else { return }
            // On the connection's queue: the answer, then at once the offer.
            s.viewer.heard(.result(request: request, status: FileStatus.ok, detail: "", id: FileMessage.hostIdBit | 1))
            r.send(s, false)
        }
        b.handle(.listing(request: 1, status: FileStatus.ok, detail: "", more: false, entries: [.init(id: 1, kind: .start, size: 0, mtimeMs: 0, name: "Home")]))
        b.handle(.listing(request: 2, status: FileStatus.ok, detail: "", more: false, entries: [
            .init(id: 2, kind: .file, size: 1, mtimeMs: 0, name: "first.bin"), .init(id: 3, kind: .folder, size: 0, mtimeMs: 0, name: "folder"),
        ]))
        b.get([2, 3], into: r.url("chosen")) { u in saved.with { $0.append(u) } }
        try await r.done(false)
        #expect(r.arrived("chosen") && r.names("viewer").isEmpty)
        try await FilesGoOnTests.eventually("who asked is told") { saved.now.count == 1 }
        #expect(saved.now[0]?.count == 2)
        await r.hangUp(s, lost: false)
    }

    /// Cancelled before its offer came: it goes nowhere, also not where received files always go.
    @Test func aCancelledDownloadDoesntArriveLater() async throws {
        let r = try Rig()
        let s = r.connect(.never), ended = FilesGoOnTests.Box(0)
        s.viewer.want(1, into: r.url("chosen"), only: Self.all) { u in if u == nil { ended.with { $0 += 1 } } }
        s.viewer.cancelAll()
        s.viewer.heard(.result(request: 1, status: FileStatus.ok, detail: "", id: FileMessage.hostIdBit | 1))
        r.send(s, false)
        try await r.says("refused") { if case let .failed(why) = $0 { why.contains("asked for") } else { false } }
        #expect(ended.now == 1 && r.names("chosen").isEmpty && r.names("viewer").isEmpty)
        // On a connection for files alone that is so for everything that nobody asked for.
        s.viewer.engine.queue.sync { s.viewer.engine.config.onlyWanted = true }
        r.send(s, false)
        try await r.says("refused too") { if case let .failed(why) = $0 { why.contains("asked for") } else { false } }
        #expect(r.names("viewer").isEmpty)
        await r.hangUp(s, lost: false)
    }

    @Test func anUploadSaysWhereItGoesFirstAndIsNeverSentElsewhere() async throws {
        let r = try Rig()
        let s = r.connect(.after(1 << 20)), told = FilesGoOnTests.Box([(UInt32, Bool)]())
        let into = { [weak s] (id: UInt32) in told.with { $0.append((id, s?.viewer.engine.out?.id == id)) } }
        s.viewer.send(r.files, into: into)
        s.viewer.send([r.url("from/first.bin")], into: into)
        try await r.lose(s)
        #expect(told.now.count == 1 && told.now[0].1 && !FileOffers.isHostId(told.now[0].0))
        // The one that ran goes on. The other one's folder has no number on the next connection.
        try await r.says("the waiting one is over") { $0 == .failed(KeptTransfers.lost) }
        let again = r.connect(.never)
        try await r.says("the first one is done") { if case .sent(3, _) = $0 { true } else { false } }
        #expect(r.arrived("host") && told.now.count == 1)
        #expect(again.viewer.engine.queue.sync { again.viewer.engine.pending.isEmpty && again.viewer.engine.out == nil })
        await r.hangUp(again, lost: false)
    }

    @Test func aStagingFolderThatOthersCanChangeIsNotUsed() throws {
        typealias A = FileIncoming.Access
        let ok = { (s: A, r: A) in FileIncoming.isSafe(me: 501, staging: s, root: r) }
        let shared = A(uid: 0, gid: 0, mode: 0o1777), open = A(uid: 99, gid: 99, mode: 0o777)
        #expect(ok(A(uid: 501, gid: 20, mode: 0o700), shared), "the user's own, also in /Users/Shared")
        #expect(!ok(A(uid: 502, gid: 20, mode: 0o700), shared))
        #expect(!ok(A(uid: 502, gid: 20, mode: 0o777), open))
        #expect(!ok(A(uid: 501, gid: 20, mode: 0o770), A(uid: 501, gid: 20, mode: 0o700)))
        #expect(!ok(shared, shared))
        #expect(ok(open, open), "a volume without permissions of its own")
    }
}
