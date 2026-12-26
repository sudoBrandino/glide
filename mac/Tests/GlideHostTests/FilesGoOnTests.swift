import CryptoKit
import Foundation
@testable import GlideCore
import Testing

/// Going on after a lost connection (PROTOCOL.md §6.9): a viewer's window and the sessions of a host,
/// whose connection breaks at a chosen place. The same cases as `kept_tests.rs`.
@Suite struct FilesGoOnTests {
    static let host = FilePeer(key: Data(repeating: 7, count: 32)), viewer = FilePeer(key: Data(repeating: 9, count: 32))
    static let caps = FileMessage.capsReceive | FileMessage.capsSend | FileMessage.capsResume
    static let big = 3 << 20
    static let locked = "The other computer is locked"

    /// What breaks the connection: this many bytes of file data went over, or everything but the word that
    /// all arrived. `holdsData`: it doesn't break, but from the first file data on only a cancel gets through,
    /// so the transfer can't be over before the test is.
    enum Break { case never, after(UInt64), beforeDone, holdsData }

    /// Shared by the queues of both ends.
    final class Box<T>: @unchecked Sendable {
        private let lock = NSLock()
        private var value: T
        init(_ v: T) { value = v }
        func with<R>(_ f: (inout T) -> R) -> R { lock.withLock { f(&value) } }
        var now: T { with { $0 } }
    }

    final class Session: @unchecked Sendable {
        let host: FileTransferEngine, viewer: ViewerFiles
        let down = Box(false), held = Box(false), data = Box(UInt64(0))
        init(host: FileTransferEngine, viewer: ViewerFiles) { self.host = host; self.viewer = viewer }

        /// The message, through the real encoding, or nil if the line is down.
        func over(_ m: FileMessage, _ cut: Break) -> FileMessage? {
            if case .holdsData = cut {
                if case .chunk = m { held.with { $0 = true } }
                if held.now { guard case .cancel = m else { return nil } }
            }
            if case let .chunk(_, _, _, d) = m {
                let at = data.with { $0 += UInt64(d.count); return $0 }
                if case let .after(n) = cut, at > n { down.with { $0 = true } }
            }
            if case .beforeDone = cut, case .done = m { down.with { $0 = true } }
            return down.now ? nil : try? FileMessage.decode(m.encoded)
        }
    }

    final class Rig: @unchecked Sendable {
        let dir: URL
        let window: KeptTransfers, hosts: KeptTransfers
        let isLocked = Box(false)
        let said = Box([ViewerFiles.Notice]()), hostSaid = Box([FileTransferEngine.Event]()), audit = Box([(sent: Bool, FileTransferred)]())

        init(keepFor: TimeInterval = KeptTransfers.keepFor) throws {
            dir = FileManager.default.temporaryDirectory.appendingPathComponent("glide-go-on-\(UUID().uuidString)")
            window = KeptTransfers(keepFor: keepFor); hosts = KeptTransfers(keepFor: keepFor)
            for d in ["viewer", "host", "from/folder"] { try FileManager.default.createDirectory(at: url(d), withIntermediateDirectories: true) }
            try FilesGoOnTests.first.write(to: url("from/first.bin"))
            try FilesGoOnTests.large.write(to: url("from/folder/big.bin"))
            try Data().write(to: url("from/folder/empty"))
            window.onOver = { [said] _ in said.with { $0.append(.failed(KeptTransfers.lost)) } }
        }

        deinit {
            window.forget(); hosts.forget()
            try? FileManager.default.removeItem(at: dir)
        }

        func url(_ p: String) -> URL { dir.appendingPathComponent(p) }
        var files: [URL] { [url("from/first.bin"), url("from/folder")] }

        func arrived(_ at: String) -> Bool {
            let same = { (n: String) in FileManager.default.contents(atPath: self.url("\(at)/\(n)").path) == FileManager.default.contents(atPath: self.url("from/\(n)").path) }
            return names(at) == ["first.bin", "folder"] && same("first.bin") && same("folder/big.bin") && same("folder/empty")
        }

        func names(_ at: String) -> [String] { ((try? FileManager.default.contentsOfDirectory(atPath: url(at).path)) ?? []).sorted() }
        func halfFiles(_ at: String) -> Int { names("\(at)/\(FileIncoming.stagingName)").count }

        func connect(_ cut: Break, caps: UInt32 = FilesGoOnTests.caps, to: FilePeer = FilesGoOnTests.host, hostFiles: Bool = true, clipboard: Bool = true) -> Session {
            let h = FileTransferEngine(config: .init(downloadDir: url("host"), receive: hostFiles, hostRole: true, mark: { _ in }, kept: hosts))
            h.peerLimits = FileLimits(maxTotalBytes: .max, maxFiles: .max)
            h.config.send = hostFiles; h.config.sendCopied = clipboard
            h.withheldCopied = { [isLocked] in isLocked.now ? FilesGoOnTests.locked : nil }
            h.onEvent = { [hostSaid] e in hostSaid.with { $0.append(e) } }
            h.identify(FilesGoOnTests.viewer)
            let wire = Box<Session?>(nil)
            let v = ViewerFiles(.init(downloadDir: url("viewer"), peer: "Gaming PC", kept: window),
                                send: { m, sent in if let m = wire.now?.over(m, cut) { h.handle(m) }; sent?() }, canSendBulk: { true })
            v.engine.askAgain = 0.05
            v.onNotice = { [said] n in said.with { $0.append(n) } }
            v.onAudit = { [audit] s, t in audit.with { $0.append((s, t)) } }
            let s = Session(host: h, viewer: v)
            wire.with { $0 = s }
            h.send = { [weak h] m, bulk in
                if let m = wire.now?.over(m, cut) { wire.now?.viewer.handle(m) }
                if bulk { h?.kick() }
            }
            // In either order: they come on different queues.
            let first = Bool.random()
            if first { v.identify(to) }
            v.handle(.caps(flags: caps, maxTotalBytes: 8 << 30, maxFiles: 10_000))
            if !first { v.identify(to) }
            open.with { $0.append(wire) }
            return s
        }

        private let open = Box([Box<Session?>]())

        func send(_ s: Session, _ toHost: Bool) { if toHost { s.viewer.send(files) } else { s.host.sendItems(files, withheld: s.host.withheldCopied) } }

        /// Waits until the line broke, and tells both ends.
        func lose(_ s: Session) async throws {
            try await FilesGoOnTests.eventually("the line breaks") { s.down.now }
            await hangUp(s, lost: true)
        }

        func hangUp(_ s: Session, lost: Bool) async {
            s.down.with { $0 = true }
            s.viewer.stop(lost: lost)
            await withCheckedContinuation { c in s.host.stop(lost: lost) { c.resume() } }
            await withCheckedContinuation { c in s.viewer.engine.queue.async { c.resume() } }
        }

        /// The first notice like that, which is then forgotten with all before it.
        @discardableResult
        func says(_ what: String, _ f: @escaping (ViewerFiles.Notice) -> Bool) async throws -> ViewerFiles.Notice? {
            let found = Box<ViewerFiles.Notice?>(nil)
            try await FilesGoOnTests.eventually(what) {
                self.said.with { all in
                    guard let i = all.firstIndex(where: f) else { return false }
                    found.with { $0 = all[i] }
                    all.removeFirst(i + 1)
                    return true
                }
            }
            return found.now
        }

        /// Fails at once, and says why, if the transfer was given up.
        func done(_ toHost: Bool) async throws {
            let end = try await says("done") {
                switch $0 {
                case .sent(3, _): return toHost
                case .received(3, _, _): return !toHost
                case .failed: return true
                default: return false
                }
            }
            if case let .failed(why)? = end { Issue.record("it was given up: \(why)"); throw CancellationError() }
        }

        func over() async throws { try await says("it is over") { $0 == .failed(KeptTransfers.lost) } }
    }

    static func eventually(_ what: String, _ ok: () -> Bool) async throws {
        for _ in 0..<4000 {
            if ok() { return }
            try await Task.sleep(nanoseconds: 5_000_000)
        }
        Issue.record("timed out waiting for: \(what)")
        throw CancellationError()
    }

    private static let first = data(300_000, 1), large = data(big, 2)  // once: slow without optimization
    static func data(_ n: Int, _ seed: UInt8) -> Data { Data((0..<n).map { UInt8(truncatingIfNeeded: $0 / 7) ^ UInt8(truncatingIfNeeded: $0 >> 11) ^ seed }) }

    @Test(arguments: [true, false], [100_000, 300_000, 2_000_000] as [UInt64])
    func goesOnWhereItWas(toHost: Bool, cut: UInt64) async throws {
        let r = try Rig(), at = toHost ? "host" : "viewer"
        var s = r.connect(.after(cut))
        r.send(s, toHost)
        try await r.lose(s)
        try await r.says("paused") { $0 == .paused }
        #expect(!r.arrived(at))
        s = r.connect(.never)
        try await r.says("goes on") { if case .goesOn(!toHost, 3, _) = $0 { return true } else { return false } }
        try await r.done(toHost)
        try await Self.eventually("everything is there") { r.arrived(at) }
        // What had arrived isn't sent again, but for what was on its way.
        #expect(s.data.now <= UInt64(300_000 + Self.big) - cut + 2 * FileMessage.sendWindow)
        #expect(r.window.isEmpty && r.hosts.isEmpty && s.viewer.state?.busy == false)
        await r.hangUp(s, lost: false)
    }

    @Test(arguments: [true, false]) func lostAgainAndAgain(toHost: Bool) async throws {
        let r = try Rig()
        var s = r.connect(.after(400_000))
        r.send(s, toHost)
        try await r.lose(s)
        for _ in 0..<3 { try await r.lose(r.connect(.after(700_000))) }
        s = r.connect(.never)
        try await r.done(toHost)
        try await Self.eventually("everything is there") { r.arrived(toHost ? "host" : "viewer") }
        await r.hangUp(s, lost: false)
    }

    @Test func onlyTheWordThatItArrivedWasLost() async throws {
        let r = try Rig()
        var s = r.connect(.beforeDone)
        r.send(s, true)
        try await r.lose(s)
        #expect(r.arrived("host"))
        s = r.connect(.never)
        try await r.done(true)
        #expect(s.data.now == 0)
        #expect(r.arrived("host"))
        await r.hangUp(s, lost: false)
    }

    @Test func aLockedHostKeepsItsFilesUntilItIsUnlocked() async throws {
        let r = try Rig()
        var s = r.connect(.after(2_000_000))
        r.send(s, false)
        try await r.lose(s)
        r.isLocked.with { $0 = true }
        s = r.connect(.never)
        try await r.says("why it waits") { $0 == .info(Self.locked) }
        try await Task.sleep(nanoseconds: 300_000_000)
        #expect(s.data.now == 0, "a locked host sends nothing")
        #expect(r.halfFiles("viewer") == 1)
        #expect(s.viewer.state?.busy == true)
        // The connection may go meanwhile, too.
        await r.hangUp(s, lost: true)
        s = r.connect(.never)
        r.isLocked.with { $0 = false }
        try await r.done(false)
        try await Self.eventually("everything is there") { r.arrived("viewer") }
        await r.hangUp(s, lost: false)
    }

    /// Going on is a new request, so what is allowed now counts.
    @Test(arguments: [true, false]) func whatWasTurnedOffMeanwhileDoesNotGoOn(toHost: Bool) async throws {
        let r = try Rig()
        var s = r.connect(.after(2_000_000))
        r.send(s, toHost)
        try await r.lose(s)
        s = r.connect(.never, hostFiles: false)
        try await r.over()
        try await Self.eventually("nothing is kept") { r.halfFiles("viewer") + r.halfFiles("host") == 0 && r.hosts.isEmpty }
        #expect(s.data.now == 0)
        // Nor when it is on again.
        await r.hangUp(s, lost: true)
        s = r.connect(.never)
        try await Task.sleep(nanoseconds: 200_000_000)
        #expect(s.data.now == 0)
        await r.hangUp(s, lost: false)
    }

    /// A viewer's own files have nothing to do with the clipboard here.
    @Test(arguments: [true, false]) func withoutClipboardSyncNoCopiedFileGoesOn(toHost: Bool) async throws {
        let r = try Rig()
        var s = r.connect(.after(2_000_000))
        r.send(s, toHost)
        try await r.lose(s)
        s = r.connect(.never, clipboard: false)
        if toHost { try await r.done(true) } else {
            try await r.over()
            #expect(s.data.now == 0 && r.halfFiles("viewer") == 0)
        }
        await r.hangUp(s, lost: false)
    }

    /// `Server.endSessions(of:)`, when a pairing is removed.
    @Test func anUnpairedComputerLeavesNoHalfFile() async throws {
        let r = try Rig()
        let s = r.connect(.after(2_000_000))
        r.send(s, true)
        try await r.lose(s)
        r.hosts.forget(FilePeer(key: Data(repeating: 8, count: 32)))
        #expect(r.halfFiles("host") == 1, "somebody else's pairing")
        r.hosts.forget(Self.viewer)
        #expect(r.halfFiles("host") == 0 && r.hosts.isEmpty)
    }

    /// The host was started again, or is an older one now, or nobody comes back.
    @Test(arguments: [true, false]) func aHostThatForgotEndsIt(toHost: Bool) async throws {
        for older in [false, true] {
            let r = try Rig()
            var s = r.connect(.after(2_000_000))
            r.send(s, toHost)
            try await r.lose(s)
            if !older { r.hosts.forget() }
            s = r.connect(.never, caps: older ? Self.both : Self.caps)
            try await r.over()
            #expect(r.halfFiles("viewer") == 0 && s.viewer.state?.busy == false)
            // New ones work as ever.
            r.send(s, toHost)
            try await r.says("done") { if case .sent = $0 { return true } else if case .received = $0 { return true } else { return false } }
            #expect(r.halfFiles("host") == 0, "a new one to the host ends what it kept")
            await r.hangUp(s, lost: false)
        }
    }

    static let both = FileMessage.capsReceive | FileMessage.capsSend

    @Test(arguments: [true, false]) func anOlderHostIsNeverAsked(toHost: Bool) async throws {
        let r = try Rig()
        let s = r.connect(.after(2_000_000), caps: Self.both)
        r.send(s, toHost)
        try await r.lose(s)
        try await r.over()
        #expect(r.window.isEmpty && r.halfFiles("viewer") == 0)
    }

    @Test func anotherComputerGetsNothingOfIt() async throws {
        let r = try Rig()
        var s = r.connect(.after(2_000_000))
        s.viewer.send(r.files)
        s.viewer.send([r.url("from/first.bin")])  // waits its turn
        try await r.lose(s)
        s = r.connect(.never, to: FilePeer(key: Data(repeating: 8, count: 32)))
        try await Task.sleep(nanoseconds: 200_000_000)
        #expect(s.data.now == 0)
        await r.hangUp(s, lost: true)
        // It isn't lost for the computer it was for, nor what waited.
        s = r.connect(.never)
        try await r.done(true)
        try await r.says("the second") { if case .sent(1, 300_000) = $0 { return true } else { return false } }
        await r.hangUp(s, lost: false)
        // The same viewer in a managed session, or with another user, is another one.
        let a = FilePeer(key: Self.viewer.key, user: "a"), b = FilePeer(key: Self.viewer.key, user: "b")
        #expect(a != Self.viewer && a != b)
    }

    @Test(arguments: [true, false]) func aFileThatChangedMeanwhileDoesNotGoOn(toHost: Bool) async throws {
        let r = try Rig()
        var s = r.connect(.after(2_000_000))
        r.send(s, toHost)
        try await r.lose(s)
        // As long as before.
        try Self.data(Self.big, 3).write(to: r.url("from/folder/big.bin"))
        try FileManager.default.setAttributes([.modificationDate: Date() + 5], ofItemAtPath: r.url("from/folder/big.bin").path)
        s = r.connect(.never)
        try await r.says("it failed") { if case .failed = $0 { return true } else { return false } }
        // The folder gets its new name right after the half file is gone.
        try await Self.eventually("the half file is gone, and no folder looks complete") {
            r.halfFiles("viewer") + r.halfFiles("host") == 0 && !r.names("host").contains("folder") && !r.names("viewer").contains("folder")
        }
        await r.hangUp(s, lost: false)
    }

    /// Cancelled while it waits for the host, or left by the user.
    @Test(arguments: [true, false], [true, false]) func whatTheUserEndsDoesNotComeBack(toHost: Bool, cancel: Bool) async throws {
        let r = try Rig()
        var s = r.connect(.after(2_000_000))
        r.send(s, toHost)
        try await r.lose(s)
        #expect(!r.window.isEmpty)
        if cancel {
            // Nothing else holds back what goes to the host.
            r.isLocked.with { $0 = true }
            s = r.connect(.holdsData)
            if !toHost { try await r.says("why it waits") { $0 == .info(Self.locked) } }
            s.viewer.cancelAll()
            try await r.says("cancelled") { $0 == .failed("File transfer cancelled") }
            try await Self.eventually("nothing waits") { r.window.isEmpty && r.hosts.isEmpty }
            await r.hangUp(s, lost: false)
        } else {
            r.window.forget()  // the window closed
        }
        #expect(r.window.isEmpty && r.halfFiles("viewer") == 0)
        s = r.connect(.never)
        s.viewer.send([r.url("from/first.bin")])
        try await r.says("sent") { if case .sent(1, _) = $0 { return true } else { return false } }
        #expect(r.halfFiles("host") == 0 && s.data.now == 300_000)
        await r.hangUp(s, lost: false)
    }

    @Test func aHostThatEndsTheSessionKeepsNothing() async throws {
        let r = try Rig()
        let s = r.connect(.after(2_000_000))
        r.send(s, true)
        try await Self.eventually("the line breaks") { s.down.now }
        s.viewer.stop(lost: true)
        await withCheckedContinuation { c in s.host.stop { c.resume() } }
        #expect(r.hosts.isEmpty && r.halfFiles("host") == 0)
        #expect(r.names("host").contains("folder (incomplete)"))
    }

    /// Glide quits: what it waits for is really done by then.
    @Test func aViewerThatQuitsLeavesNoHalfFolder() async throws {
        let r = try Rig()
        let s = r.connect(.after(2_000_000))
        r.send(s, false)
        try await Self.eventually("the line breaks") { s.down.now }
        await withCheckedContinuation { c in s.viewer.stop { c.resume() } }
        #expect(r.window.isEmpty && r.halfFiles("viewer") == 0)
        #expect(r.names("viewer").contains("folder (incomplete)") && !r.names("viewer").contains("folder"))
        await r.hangUp(s, lost: false)
    }

    @Test(arguments: [true, false]) func waitsOnlySoLong(toHost: Bool) async throws {
        let r = try Rig(keepFor: 0.3)
        let s = r.connect(.after(2_000_000))
        r.send(s, toHost)
        try await r.lose(s)
        try await r.over()
        try await Self.eventually("nothing is kept") { r.window.isEmpty && r.hosts.isEmpty && r.halfFiles("viewer") + r.halfFiles("host") == 0 }
    }

    /// The old connection leaves its transfer behind and is gone while the new one asks for it: whatever the order, the
    /// answer is the transfer or "later", never "there is none".
    @Test func handedOverWhileSomebodyAsks() throws {
        let kept = KeptTransfers(), who = Self.viewer
        for id in 1...3000 as ClosedRange<UInt32> {
            let o = FileOutgoing(id: id, FileCollection(files: [], skipped: [])), offer = o.offer.fingerprint
            kept.entered(who); kept.entered(who)
            let asks = Box(false), gone = DispatchSemaphore(value: 0)
            DispatchQueue.global().async {
                while !asks.now {}
                for _ in 0..<(id % 64) { _ = asks.now }  // at another moment each time
                kept.put(.init(who: who, og: o, copied: false, until: kept.deadline), epoch: kept.epoch)
                kept.left(who)
                gone.signal()
            }
            var found = kept.find(out: who, id: id, offer: offer)
            asks.with { $0 = true }
            while case .later = found { found = kept.find(out: who, id: id, offer: offer) }
            gone.wait()
            kept.left(who)
            guard case .it = found else { Issue.record("given up at \(id)"); return }
        }
        #expect(kept.isEmpty && !kept.others(who))
    }

    /// The new connection is there before the old one was put away.
    @Test(arguments: [true, false]) func theNextConnectionIsFaster(toHost: Bool) async throws {
        let r = try Rig()
        let old = r.connect(.after(2_000_000))
        r.send(old, toHost)
        try await Self.eventually("the line breaks") { old.down.now }
        let s = r.connect(.never)
        try await Task.sleep(nanoseconds: 120_000_000)
        old.viewer.stop(lost: true)
        try await Task.sleep(nanoseconds: 120_000_000)
        old.host.stop(lost: true)
        try await r.done(toHost)
        try await Self.eventually("everything is there") { r.arrived(toHost ? "host" : "viewer") }
        await r.hangUp(s, lost: false)
    }

    @Test(arguments: [true, false]) func eachConnectionRecordsWhatWentOverInIt(toHost: Bool) async throws {
        let r = try Rig()
        var s = r.connect(.after(2_000_000))
        r.send(s, toHost)
        try await r.lose(s)
        s = r.connect(.never)
        try await r.done(toHost)
        await r.hangUp(s, lost: false)
        let viewer = r.audit.now, host = r.hostSaid.now.compactMap { e -> FileTransferred? in if case let .transferred(_, t) = e { return t } else { return nil } }
        for (all, sends) in [(viewer.map(\.1), toHost), (host, !toHost)] {
            let whole = all.filter { !$0.partial }
            #expect(whole.map(\.files) == [1, 2] && whole.map(\.bytes) == [300_000, UInt64(Self.big)], "\(all)")
            // The half one counts too, on the side that gave it away.
            #expect(all.filter(\.partial).count == (sends ? 1 : 0), "\(all)")
        }
        #expect(viewer.allSatisfy { $0.sent == toHost })
    }

    /// Its numbers start again, so the same file can have the number that it had before.
    @Test func aViewerThatWasStartedAgain() throws {
        let k = KeptTransfers()
        k.finish(Self.viewer, id: 1, offer: Data([1]), files: 3)
        #expect(k.wasFinished(Self.viewer, id: 1, offer: Data([1])) == 3)
        #expect(k.wasFinished(Self.host, id: 1, offer: Data([1])) == nil && k.wasFinished(Self.viewer, id: 1, offer: Data([2])) == nil)
        k.offered(Self.viewer, id: 1)
        #expect(k.wasFinished(Self.viewer, id: 1, offer: Data([1])) == nil)
        #expect(k.nextId() == 1 && k.nextId() == 2)
        #expect(FileIncoming.staleTempAge > KeptTransfers.keepFor)
    }

    @Test func aPositionThatCannotBe() throws {
        let dir = FileManager.default.temporaryDirectory.appendingPathComponent("glide-position-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        defer { try? FileManager.default.removeItem(at: dir) }
        for (n, len) in [("a", 10), ("b", 20)] { try Self.data(len, 0).write(to: dir.appendingPathComponent(n)) }
        let c = try FileCollector.collect([dir.appendingPathComponent("a"), dir.appendingPathComponent("b")], limits: FileLimits()).get()
        let o = FileOutgoing(id: 1, c)
        #expect(!o.goOn(index: 0, offset: 1), "nothing was sent yet")
        while true { if case .chunk(_, 1, _, _)? = try o.next() { break } }
        for (index, offset) in [(0, 11), (1, 21), (2, 0), (2, 1), (3, 0), (.max, 0), (0, .max)] as [(UInt32, UInt64)] {
            #expect(!o.goOn(index: index, offset: offset), "\(index) \(offset)")
        }
        #expect(o.goOn(index: 1, offset: 5) && o.sent == 15)
        guard case let .chunk(_, 1, 5, rest)? = try o.next() else { Issue.record("no chunk"); return }
        #expect(rest == Self.data(20, 0)[5...])
        guard case let .end(_, 1, sha)? = try o.next() else { Issue.record("no end"); return }
        #expect(sha == Data(SHA256.hash(data: Self.data(20, 0))))
    }

    /// Judged like the transfer itself; the host can always say no.
    @Test func permissions() {
        let to = CloudPermissions(control: true, clipboard: .both, files: .toHost, audio: true), from = CloudPermissions(control: true, clipboard: .both, files: .toViewer, audio: true)
        let ask = { (id: UInt32) in FileMessage.resume(id: id, offer: Data(repeating: 1, count: 32), index: 0, offset: 0) }
        let at = { (id: UInt32, st: UInt8) in FileMessage.resumeAt(id: id, status: st, detail: "", index: 0, offset: 0) }
        let hosts = FileMessage.hostIdBit | 1
        for (p, yes, no) in [(to, 1, hosts), (from, hosts, 1)] as [(CloudPermissions, UInt32, UInt32)] {
            #expect(ManagedPermissions.fileAllowed(ask(yes), p, fromViewer: true) && ManagedPermissions.fileAllowed(at(yes, 0), p, fromViewer: false))
            #expect(!ManagedPermissions.fileAllowed(ask(no), p, fromViewer: true) && !ManagedPermissions.fileAllowed(at(no, 0), p, fromViewer: false))
            #expect(ManagedPermissions.fileAllowed(at(no, 1), p, fromViewer: false))
            #expect(!ManagedPermissions.fileAllowed(ask(yes), p, fromViewer: false) && !ManagedPermissions.fileAllowed(at(yes, 0), p, fromViewer: true))
        }
    }
}
