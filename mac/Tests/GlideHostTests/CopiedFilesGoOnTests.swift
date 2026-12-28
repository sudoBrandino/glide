import CryptoKit
import Darwin
import Foundation
@testable import glide_host
@testable import GlideCore
import Testing

/// Pastes that go on after a lost connection (PROTOCOL.md §6.9), at the side with the files: this Mac as the host
/// (`FilePaste.End.viewer` pastes) and as the viewer (`.host` pastes). `PasteGoesOnTests` is about the other side. The same
/// cases as in `copied.rs`.
@Suite struct CopiedFilesGoOnTests {
    typealias Box = FilesGoOnTests.Box
    static let caps = FileMessage.capsReceive | FileMessage.capsClip | FileMessage.capsPaste | FileMessage.capsPasteResume
    static let me = FilePeer(key: Data([1])), other = FilePeer(key: Data([2]))
    static let big = FilePasteTests.contents(0, 3_000_000), small = FilePasteTests.contents(1, 50_000)
    static let time = Date(timeIntervalSince1970: 1_700_000_000)
    static func sha(_ d: Data) -> Data { Data(SHA256.hash(data: d)) }

    /// A folder that is gone with the test.
    final class Dir: @unchecked Sendable {
        let url = FileManager.default.temporaryDirectory.appendingPathComponent("glide-copied-goes-on-\(UUID().uuidString)")
        init() throws { try FileManager.default.createDirectory(at: url, withIntermediateDirectories: true) }
        deinit { try? FileManager.default.removeItem(at: url) }
        @discardableResult func put(_ name: String, _ d: Data) throws -> URL {
            let u = url.appendingPathComponent(name)
            try d.write(to: u)
            try FileManager.default.setAttributes([.modificationDate: CopiedFilesGoOnTests.time], ofItemAtPath: u.path)
            return u
        }
    }

    /// One connection, which goes down once so many bytes of contents went over.
    final class Line: @unchecked Sendable {
        let clips: FileClipHost
        let down = Box(false), said = Box([FileMessage]()), asked = Box([FileMessage]()), events = Box([FileClipHost.Event]())
        let cut: UInt64
        init(_ c: FileClipHost, cut: UInt64) { clips = c; self.cut = cut }

        var bytes: UInt64 { said.now.reduce(0) { if case let .chunk(_, _, _, d) = $1 { $0 + UInt64(d.count) } else { $0 } } }
        var fetches: [[UInt64]] { asked.now.compactMap { if case let .clipFetch(_, _, first, offset) = $0 { [UInt64(first), offset] } else { nil } } }
        func over(_ m: FileMessage, _ log: Box<[FileMessage]>, viewers: Bool) -> FileMessage? {
            if case .chunk = m, bytes >= cut { down.with { $0 = true } }
            guard !down.now else { return nil }
            log.with { $0.append(m) }
            if viewers { if case let .file(m)? = try? ClientMessage.decode(ClientMessage.file(m).encoded) { return m } } else {
                if case let .file(m)? = try? HostMessage.decode(HostMessage.file(m).encoded) { return m }
            }
            Issue.record("\(m) doesn't go over")
            return nil
        }
        func stop(lost: Bool) async {
            down.with { $0 = true }
            await withCheckedContinuation { c in clips.stop(lost: lost) { c.resume() } }
        }
    }

    /// The real sender, one for each connection, and the real side that pastes, for all of them.
    final class Rig: @unchecked Sendable {
        let dir: Dir, end: FilePaste.End, store: KeptClips, paste: FilePaste, isLocked = Box(false), events = Box([FilePaste.Event]())
        init(_ end: FilePaste.End, store: KeptClips = KeptClips()) throws {
            dir = try Dir(); self.end = end; self.store = store
            try dir.put("big", CopiedFilesGoOnTests.big)
            try dir.put("small", CopiedFilesGoOnTests.small)
            paste = FilePaste(end, limits: FileLimits()) { [events] e in events.with { $0.append(e) } }
            paste.askAgain = 0.05
        }
        deinit { paste.disconnected() }
        var urls: [URL] { [dir.url.appendingPathComponent("big"), dir.url.appendingPathComponent("small")] }

        func connect(cut: UInt64 = .max, caps: UInt32 = CopiedFilesGoOnTests.caps, _ who: FilePeer = CopiedFilesGoOnTests.me) -> Line {
            let c = FileClipHost(limits: FileLimits(), peer: end == .viewer ? .viewer : .host), l = Line(c, cut: cut), fromViewer = end == .host
            c.askAgain = 0.05
            c.isLocked = { [isLocked] in isLocked.now }
            c.onEvent = { [events = l.events] e in events.with { $0.append(e) } }
            c.send = { [weak l, weak c, paste] m, bulk in
                if let m = l?.over(m, l!.said, viewers: fromViewer) { paste.handle(m) }
                if case let .clipListing(clip, _, _, _, _) = m { c?.listingSent(clip) }
                if bulk { c?.kick() }
            }
            paste.connected { [weak l] m in if let l, let m = l.over(m, l.asked, viewers: !fromViewer) { l.clips.handle(m) } }
            paste.identify(who)
            // In either order: a viewer learns them on different queues. A host knows both before it says its caps.
            if fromViewer { paste.setCaps(caps) }
            let first = Bool.random()
            if first { c.goOn(from: store, as: who) }
            c.setCaps(caps)
            if !first { c.goOn(from: store, as: who) }
            if !fromViewer { paste.setCaps(caps) }
            return l
        }

        func list(_ l: Line) async throws -> FilePaste.Listing {
            l.clips.announce(urls)
            try await FilesGoOnTests.eventually("it is announced") { self.paste.current != nil }
            let c = try #require(paste.current)
            return try paste.listing(gen: c.gen, clip: c.id).get()
        }
        func lose(_ l: Line) async throws {
            try await FilesGoOnTests.eventually("the line breaks") { l.down.now }
            paste.lost()
            await l.stop(lost: true)
        }
    }

    @Test(arguments: [FilePaste.End.viewer, .host]) func inTheMiddleOfAFile(end: FilePaste.End) async throws {
        let r = try Rig(end)
        var l = r.connect(cut: 1_000_000)
        let list = try await r.list(l), big = PasteGoesOnTests.inBackground(r.paste.reader(list, item: 0)!)
        try await r.lose(l)
        let before = l.bytes
        #expect(big.now == nil && r.store.waits(for: Self.me))
        // Lost again, and again.
        l = r.connect(cut: 500_000)
        try await r.lose(l)
        let middle = l.bytes
        l = r.connect()
        #expect(try await PasteGoesOnTests.done(big).get() == Self.big)
        #expect(try FilePasteTests.all(r.paste.reader(list, item: 1)!) == Self.small)
        #expect(l.fetches.count == 1 && l.fetches[0][0] == 0 && l.fetches[0][1] >= 1_000_000)
        #expect(before + middle + l.bytes <= UInt64(Self.big.count + Self.small.count) + 2 * FileMessage.sendWindow, "what arrived isn't sent again")
        #expect(l.said.now.contains { if case .end(_, 0, Self.sha(Self.big)) = $0 { true } else { false } }, "of the whole file")
        let name = (end == .viewer ? FileMessage.fetchIdBits : FileMessage.hostFetchIdBit) | list.clip
        let both = l.asked.now + l.said.now
        #expect(both.contains { if case .resume(name, _, 0, 0) = $0 { true } else { false } } && both.contains(.resumeAt(id: name, status: 0, detail: "", index: 0, offset: 0)))
        #expect(r.events.now.allSatisfy { switch $0 { case .failed, .broken: false; default: true } }, "nobody hears of an error")
        #expect(!r.store.waits(for: Self.me))
        await l.stop(lost: false)
    }

    @Test(arguments: [FilePaste.End.viewer, .host]) func betweenTwoFiles(end: FilePaste.End) async throws {
        let r = try Rig(end)
        var l = r.connect()
        let list = try await r.list(l)
        #expect(try FilePasteTests.all(r.paste.reader(list, item: 0)!) == Self.big)
        l.down.with { $0 = true }
        try await r.lose(l)
        let small = PasteGoesOnTests.inBackground(r.paste.reader(list, item: 1)!)
        l = r.connect()
        #expect(try await PasteGoesOnTests.done(small).get() == Self.small)
        #expect(l.fetches == [[1, 0]] && l.bytes == UInt64(Self.small.count))
        await l.stop(lost: false)
    }

    /// The viewer is back before the last connection was put away: nothing is lost then either.
    @Test(arguments: [FilePaste.End.viewer, .host]) func backBeforeTheLastOneIsPutAway(end: FilePaste.End) async throws {
        let r = try Rig(end)
        let old = r.connect(cut: 1_000_000)
        let list = try await r.list(old), big = PasteGoesOnTests.inBackground(r.paste.reader(list, item: 0)!)
        try await FilesGoOnTests.eventually("the line breaks") { old.down.now }
        r.paste.lost()
        let gate = DispatchSemaphore(value: 0)
        old.clips.queue.async { gate.wait() }  // a slow disk
        old.clips.stop(lost: true)
        let new = r.connect()
        if end == .viewer {
            try await FilesGoOnTests.eventually("not now") { new.said.now.contains { if case .resumeAt(_, FileStatus.later, "", 0, 0) = $0 { true } else { false } } }
        } else { try await Task.sleep(nanoseconds: 100_000_000) }
        #expect(big.now == nil)
        // It counts on already.
        new.clips.announce(r.urls)
        #expect(new.said.now.contains(.clip(clip: list.clip + 1, items: 2)))
        gate.signal()
        #expect(try await PasteGoesOnTests.done(big).get() == Self.big)
        await new.stop(lost: false)
    }

    enum Over: String, CaseIterable { case cancelled, cancelledAway, revoked, onPurpose, anotherPeer, hostCantGoOn, hostCouldntGoOn, forgotten, tooLate }

    /// The program that pastes gets an error, and the next connection has nothing either.
    @Test(arguments: Over.allCases, [FilePaste.End.viewer, .host]) func whereItDoesntGoOn(_ how: Over, end: FilePaste.End) async throws {
        let store = KeptClips(keepFor: how == .tooLate ? 0.05 : 120), r = try Rig(end, store: store)
        var l = r.connect(cut: 1_000_000, caps: how == .hostCouldntGoOn ? Self.caps & ~FileMessage.capsPasteResume : Self.caps)
        let list = try await r.list(l), big = PasteGoesOnTests.inBackground(r.paste.reader(list, item: 0)!)
        try await FilesGoOnTests.eventually("the line breaks") { l.down.now }
        r.paste.lost()
        if how == .cancelled { l.clips.cancelAll() }
        if how == .revoked { l.clips.revoke() }
        await l.stop(lost: how != .onPurpose)
        #expect(store.waits(for: Self.me) == [.cancelledAway, .anotherPeer, .hostCantGoOn, .forgotten].contains(how) || how == .tooLate)
        switch how {
        case .forgotten, .cancelledAway: store.forget(Self.me)
        case .tooLate: try await FilesGoOnTests.eventually("it is dropped, though nobody asks") { !store.waits(for: Self.me) }
        default: break
        }
        l = r.connect(caps: how == .hostCantGoOn ? Self.caps & ~FileMessage.capsPasteResume : Self.caps, how == .anotherPeer ? Self.other : Self.me)
        if end == .host {
            // A host that waits hears nothing: its time is over some time.
            l.clips.queue.sync {}
            #expect(!l.said.now.contains { if case .resume = $0 { true } else { false } }, "nothing to ask for")
            r.paste.disconnected()
        }
        #expect(try await PasteGoesOnTests.failed(big) == .lost)
        #expect(l.fetches.isEmpty && l.bytes == 0)
        await l.stop(lost: false)
    }

    // MARK: The sender alone

    /// A sender and all it says, without anybody who pastes.
    final class Raw: @unchecked Sendable {
        let c: FileClipHost, said = Box([FileMessage]()), events = Box([FileClipHost.Event]()), isLocked = Box(false), store: KeptClips
        private let next = Box(UInt32(0))
        let bits: UInt32
        init(_ peer: FileClipHost.Peer = .viewer, _ store: KeptClips = KeptClips(), who: FilePeer = CopiedFilesGoOnTests.me, caps: UInt32 = CopiedFilesGoOnTests.caps) {
            c = FileClipHost(limits: FileLimits(), peer: peer); self.store = store
            bits = peer == .viewer ? FileMessage.fetchIdBits : FileMessage.hostFetchIdBit
            c.askAgain = 0.05
            c.isLocked = { [isLocked] in isLocked.now }
            c.onEvent = { [events] e in events.with { $0.append(e) } }
            c.send = { [said, weak c] m, bulk in
                said.with { $0.append(m) }
                if case let .clipListing(clip, _, _, _, _) = m { c?.listingSent(clip) }
                if case let .chunk(id, _, _, _) = m {
                    c?.handle(.ack(id: id, bytes: said.now.reduce(0) { if case .chunk(id, _, _, let d) = $1 { $0 + UInt64(d.count) } else { $0 } }))
                }
            }
            c.setCaps(caps)
            c.goOn(from: store, as: who)
            c.queue.sync {}
        }
        /// Copied, and read by somebody. Returns its number and what names it.
        func read(_ urls: [URL]) async throws -> (clip: UInt32, sha: Data) {
            c.announce(urls)
            let clip = c.lastNumber
            c.handle(.clipList(clip: clip))
            let m = try await answer { if case .clipListing(clip, 0, _, _, _) = $0 { true } else { false } }
            return (clip, m.fingerprint)
        }
        func answer(_ f: (FileMessage) -> Bool) async throws -> FileMessage {
            try await FilesGoOnTests.eventually("an answer") { self.said.now.contains(where: f) }
            return said.now.last(where: f)!
        }
        func asks(_ clip: UInt32, _ sha: Data) -> UInt8? {
            c.handle(.resume(id: bits | clip, offer: sha, index: 0, offset: 0))
            c.queue.sync {}
            if case let .resumeAt(id, status, "", 0, 0)? = said.now.last, id == bits | clip { return status }
            return nil
        }
        /// What a fetch brings: the pieces of each file with where they start, the hashes, or why not.
        func fetch(_ clip: UInt32, _ first: UInt32, _ offset: UInt64 = 0) async throws -> (at: [UInt32: UInt64], data: [UInt32: Data], ends: [UInt32: Data], refused: UInt8?, why: String) {
            let id = bits | next.with { $0 += 1; return $0 }, files = Box(-1)
            c.queue.sync { }
            c.handle(.clipFetch(id: id, clip: clip, first: first, offset: offset))
            var at: [UInt32: UInt64] = [:], data: [UInt32: Data] = [:], ends: [UInt32: Data] = [:], refused: UInt8?, why = ""
            try await FilesGoOnTests.eventually("the fetch ends") {
                if self.said.now.contains(where: { if case .cancel(id, _, _) = $0 { true } else { false } }) { return true }
                let done = self.c.queue.sync { self.c.progress.isEmpty || self.c.progress.allSatisfy { $0.done == $0.total } }
                let ended = self.said.now.contains(where: { if case .end(id, _, _) = $0 { true } else { false } })
                return done && ended && files.with { last in let n = self.said.now.count; defer { last = n }; return last == n }
            }
            for m in said.now {
                switch m {
                case .chunk(id, let i, let o, let d): if at[i] == nil { at[i] = o }; data[i, default: Data()] += d
                case .end(id, let i, let s): ends[i] = s
                case .cancel(id, let r, let d): refused = r; why = d
                default: break
                }
            }
            c.handle(.done(id: id, files: UInt32(ends.count)))
            said.with { $0 = [] }
            return (at, data, ends, refused, why)
        }
        func stop(lost: Bool = true) async { await withCheckedContinuation { k in c.stop(lost: lost) { k.resume() } } }
    }

    @Test(arguments: [FileClipHost.Peer.viewer, .host]) func fromAnyByteOn(peer: FileClipHost.Peer) async throws {
        let d = try Dir(), r = Raw(peer), size = UInt64(Self.big.count)
        let (clip, _) = try await r.read([try d.put("a", Self.big), try d.put("b", Self.small)])
        var got = try await r.fetch(clip, 0, 1_000_007)
        #expect(got.at == [0: 1_000_007, 1: 0] && got.data == [0: Self.big[1_000_007...], 1: Self.small] && got.ends == [0: Self.sha(Self.big), 1: Self.sha(Self.small)])
        got = try await r.fetch(clip, 0, size)
        #expect(got.data == [1: Self.small] && got.ends[0] == Self.sha(Self.big), "only its end")
        got = try await r.fetch(clip, 1, UInt64(Self.small.count))
        #expect(got.data.isEmpty && got.ends == [1: Self.sha(Self.small)])
        got = try await r.fetch(clip, 0, size + 1)
        #expect(got.refused == FileStatus.protocolError && got.data.isEmpty)
        got = try await r.fetch(clip, 2, 1)
        #expect(got.refused == FileStatus.nothing)
        await r.stop()
    }

    /// `FileAck` counts from the offset. The audit has the whole file, as on Windows.
    @Test func whatCounts() throws {
        let d = try Dir()
        let c = try FileCollector.collect([d.put("a", Self.small), d.put("b", Data([1, 2, 3]))], limits: FileLimits()).get()
        let o = FileOutgoing(id: 1, c, offset: 49_990, strict: true)
        #expect(o.total == 13 && o.sent == 0 && o.isBehind && o.startsFile)
        #expect(o.transferred.isEmpty)
        #expect(try !o.catchUp() && !o.isBehind && o.sent == 0)
        guard case let .chunk(1, 0, 49_990, rest)? = try o.next() else { Issue.record("no chunk"); return }
        #expect(rest == Self.small[49_990...] && o.sent == 10)
        #expect(o.transferred == [.init(files: 1, bytes: 50_000, names: ["a"])])
        while try o.next() != nil {}
        #expect(o.sent == o.total && o.transferred == [.init(files: 2, bytes: 50_003, names: ["a", "b"])])
        #expect(FileOutgoing(id: 1, c, first: 1, offset: 2, strict: true).total == 1)
    }

    /// The start of a large file is read again. Others don't wait for that, nor does a cancel.
    @Test func readingItAgainHoldsNobodyUp() async throws {
        let d = try Dir(), large = d.url.appendingPathComponent("large"), size = UInt64(300 << 20)
        try Data().write(to: large)
        #expect(truncate(large.path, off_t(size)) == 0)  // takes no room
        let r = Raw(), (clip, _) = try await r.read([large, try d.put("b", Self.small)])
        let id = r.bits | 1000
        r.c.handle(.clipFetch(id: id, clip: clip, first: 0, offset: size))
        #expect(try await r.fetch(clip, 1).data == [1: Self.small])
        #expect(!r.said.now.contains { if case .end(id, _, _) = $0 { true } else { false } }, "still reading")
        r.c.cancelAll()
        _ = try await r.answer { $0 == .cancel(id: id, reason: FileStatus.cancelled, detail: "cancelled on the Mac") }
        #expect(r.c.progress.isEmpty)
        await r.stop()
    }

    @Test func noFileIsPutTogetherFromTwo() async throws {
        let d = try Dir(), r = Raw(), text = Data("the first".utf8), new = Data("not first".utf8)
        let (clip, sha) = try await r.read(try ["a", "b", "c", "d"].map { try d.put($0, text) })
        // The same size and the same time, but another file.
        #expect(rename(try d.put("new", new).path, d.url.appendingPathComponent("a").path) == 0)
        // The same file, written again.
        for (name, what) in [("b", new), ("c", Data("shorter".utf8))] {
            let h = try FileHandle(forWritingTo: d.url.appendingPathComponent(name))
            try h.truncate(atOffset: 0); try h.write(contentsOf: what); try h.close()
        }
        try FileManager.default.removeItem(at: d.url.appendingPathComponent("d"))
        await r.stop()
        let s = Raw(.viewer, r.store)
        #expect(s.asks(clip, sha) == 0)
        for (i, name) in ["a", "b", "c", "d"].enumerated() {
            for at in [UInt64(4), 9] {
                let got = try await s.fetch(clip, UInt32(i), at)
                #expect(got.refused == FileStatus.sourceChanged && got.why == name && got.data.isEmpty)
            }
        }
        // Only which file it is gave the first one away: from its start it is sent.
        let got = try await s.fetch(clip, 0)
        #expect(got.data == [0: new] && got.refused == FileStatus.sourceChanged && got.why == "b")
        await s.stop()
    }

    @Test(arguments: [FileClipHost.Peer.viewer, .host]) func aLockedMacGivesNothing(peer: FileClipHost.Peer) async throws {
        let d = try Dir(), r = Raw(peer), (clip, sha) = try await r.read([try d.put("a", Self.small)])
        await r.stop()
        let s = Raw(peer, r.store)
        s.isLocked.with { $0 = true }
        if peer == .viewer { #expect(s.asks(clip, sha) == 0) } else { s.c.handle(.resumeAt(id: s.bits | clip, status: 0, detail: "", index: 0, offset: 0)) }
        #expect(try await s.fetch(clip, 0, 10).refused == FileStatus.declined)
        s.isLocked.with { $0 = false }
        #expect(try await s.fetch(clip, 0, 10).data == [0: Self.small[10...]])
        await s.stop()
    }

    /// One answer to everything that isn't there, and nothing before it.
    @Test func theHostGivesNothingAway() async throws {
        let d = try Dir(), r = Raw(), (clip, sha) = try await r.read([try d.put("a", Self.small)])
        await r.stop()
        let s = Raw(.viewer, r.store)
        #expect(try await s.fetch(clip, 0, 1).refused == FileStatus.nothing, "not before it was asked for")
        for (c, h) in [(clip, Data(count: 32)), (clip + 1, sha), (0x3FFF_FFFF, sha)] { #expect(s.asks(c, h) == FileStatus.nothing) }
        #expect(s.asks(clip, sha) == 0)
        #expect(s.asks(clip, sha) == FileStatus.nothing, "once")
        await s.stop()
        let stranger = Raw(.viewer, r.store, who: Self.other)
        #expect(stranger.asks(clip, sha) == FileStatus.nothing)
        await stranger.stop()
        let ask = FileMessage.resume(id: 0xC000_0001, offer: sha, index: 0, offset: 0), answer = FileMessage.resumeAt(id: 0x4000_0001, status: 0, detail: "", index: 0, offset: 0)
        #expect(FileClipHost.wants(ask) && !FileClipHost.wants(ask, from: .host) && FileClipHost.wants(answer, from: .host) && !FileClipHost.wants(answer))
        #expect(!FileClipHost.wants(.resume(id: 0x4000_0001, offer: sha, index: 0, offset: 0)) && !FileClipHost.wants(.resume(id: 1, offer: sha, index: 0, offset: 0)))
    }

    @Test func theViewerAsksUntilTheHostKnows() async throws {
        let d = try Dir(), r = Raw(.host), (clip, sha) = try await r.read([try d.put("a", Self.small)]), id = r.bits | clip
        let ask = FileMessage.resume(id: id, offer: sha, index: 0, offset: 0)
        let says = { (r: Raw, s: UInt8) in r.c.handle(.resumeAt(id: id, status: s, detail: "", index: 0, offset: 0)); r.c.queue.sync {} }
        let asked = { (r: Raw) in r.said.now.filter { $0 == ask }.count }
        await r.stop()
        var s = Raw(.host, r.store)
        #expect(s.said.now == [ask])
        #expect(try await s.fetch(clip, 0).refused == FileStatus.nothing, "not without an answer")
        for _ in 0..<3 {
            says(s, FileStatus.later); says(s, FileStatus.later)
            try await FilesGoOnTests.eventually("it asks again") { asked(s) == 1 }
            s.said.with { $0 = [] }
        }
        says(s, 0)
        #expect(try await s.fetch(clip, 0, 3).data == [0: Self.small[3...]])
        // Refused: it is over, whatever comes later.
        await s.stop()
        s = Raw(.host, r.store)
        #expect(asked(s) == 1)
        says(s, FileStatus.nothing); says(s, 0)
        #expect(try await s.fetch(clip, 0).refused == FileStatus.nothing)
        await s.stop()
        #expect(!r.store.waits(for: Self.me))
    }

    @Test func onlyWhatWouldStillBeGoodIsKept() async throws {
        let d = try Dir(), a = try d.put("a", Data([1])), store = KeptClips(keepFor: 120, filesKept: 6)
        let some = try (0..<4).map { try d.put("s\($0)", Data([1])) }
        func kept(_ r: Raw) async -> [UInt32] { await r.stop(); let n = Raw(.host, store); defer { n.c.cancelAll(); n.c.queue.sync {} }
            return n.said.now.compactMap { if case let .resume(id, _, _, _) = $0 { id & 0x3FFF_FFFF } else { nil } } }
        var r = Raw(.host, store)
        r.c.announce([a])
        #expect(await kept(r).isEmpty, "nobody has read it")
        r = Raw(.host, store)
        for _ in 0..<5 { _ = try await r.read([a]) }
        #expect(await kept(r) == [2, 3, 4, 5], "as many as without a loss")
        r = Raw(.host, store)
        for f in [[a], [a], [a], some] { _ = try await r.read(f) }
        #expect(await kept(r) == [2, 3, 4], "not too many files, and the newest first")
        r = Raw(.host, store)
        _ = try await r.read(some + [a, a, a])
        #expect(await kept(r).isEmpty)
        // New copies push out what waits.
        r = Raw(.viewer, store)
        let first = try await r.read([a]), second = try await r.read([a])
        await r.stop()
        r = Raw(.viewer, store)
        #expect(r.c.lastNumber == 2)
        for _ in 0..<3 { r.c.announce([a]) }
        #expect(r.said.now.contains(.clip(clip: 3, items: 1)), "no number means two things")
        #expect(r.asks(first.clip, first.sha) == FileStatus.nothing && r.asks(second.clip, second.sha) == 0)
        await r.stop(lost: false)
        #expect(!store.waits(for: Self.me))
    }

    /// A number with those bits has no name.
    @Test func largeNumbersArentKept() async throws {
        let d = try Dir(), r = Raw(), a = try d.put("a", Data([1]))
        let sha = Data(count: 32)
        let clip = FileClipHost.Clip(id: 0x3FFF_FFFE, urls: [a], files: try FileCollector.collect([a], limits: FileLimits()).get(), told: nil)
        r.store.leave(r.c, .init(last: 0x3FFF_FFFE, waiting: [.init(clip: clip, sha256: sha, until: KeptClips.now() + 60)]))
        let s = Raw(.viewer, r.store)
        _ = try await s.read([a])
        _ = try await s.read([a])
        #expect(s.c.lastNumber == 0x4000_0000)
        await s.stop()
        let t = Raw(.host, r.store)
        let asked = t.said.now.compactMap { m -> UInt32? in if case let .resume(id, _, _, _) = m { id } else { nil } }
        #expect(asked == [0x7FFF_FFFE, 0x7FFF_FFFF])
        await t.stop(lost: false)
    }

    @Test func aSecondLossGivesNoMoreTime() async throws {
        let d = try Dir(), store = KeptClips(keepFor: 0.6), r = Raw(.viewer, store), (clip, sha) = try await r.read([try d.put("a", Data([1]))])
        let t0 = KeptClips.now()
        await r.stop()
        while KeptClips.now() - t0 < 0.4 {
            await Raw(.viewer, store).stop()
            try await Task.sleep(nanoseconds: 50_000_000)
        }
        let s = Raw(.viewer, store)  // it has the list now, and drops it
        try await Task.sleep(nanoseconds: 700_000_000)
        #expect(s.asks(clip, sha) == FileStatus.nothing)
        await s.stop()
        #expect(!store.waits(for: Self.me))
    }

    @Test func aFewOtherSides() async throws {
        let d = try Dir(), a = try d.put("a", Data([1])), store = KeptClips()
        let all = (0..<5).map { FilePeer(key: Data([UInt8($0)])) }
        for w in all { let r = Raw(.viewer, store, who: w); _ = try await r.read([a]); await r.stop() }
        #expect(all.map(store.waits) == [false, true, true, true, true], "the oldest is over")
        store.forget(all[2])
        #expect(all.map(store.waits) == [false, true, false, true, true])
        store.forget(allBut: all[4])
        #expect(all.map(store.waits) == [false, false, false, false, true])
        store.forget()
        #expect(!store.waits(for: all[4]))
    }

    /// Something ends it while the connection is being put away.
    @Test func forgottenMeanwhile() async throws {
        let d = try Dir(), a = try d.put("a", Data([1]))
        for own in [true, false] {
            let r = Raw(), (clip, sha) = try await r.read([a])
            let new = Raw(.viewer, r.store)
            #expect(new.asks(clip, sha) == FileStatus.later)
            if own { new.c.cancelAll(); new.c.queue.sync {} } else { r.store.forget(Self.me) }
            #expect(new.asks(clip, sha) == FileStatus.nothing)
            await r.stop()
            #expect(new.asks(clip, sha) == FileStatus.nothing && !r.store.waits(for: Self.me))
            // What is copied after a cancel goes on.
            _ = try await new.read([a])
            await new.stop()
            #expect(r.store.waits(for: Self.me) == own)
        }
    }

    // MARK: Through the sessions

    /// A session window of this Mac, connection after connection, and a program on the other computer.
    final class Window: @unchecked Sendable {
        let dir: Dir, store = KeptClips(), there: FilePaste
        init() throws {
            dir = try Dir()
            try dir.put("a", CopiedFilesGoOnTests.big)
            there = FilePaste(.host, limits: FileLimits()) { _ in }
        }
        deinit { there.disconnected() }
        func connect(cut: UInt64 = .max, caps: UInt32 = CopiedFilesGoOnTests.caps, who: FilePeer = CopiedFilesGoOnTests.me, _ p: CloudPermissions? = nil) -> (v: ViewerFiles, sent: Box<[FileMessage]>, down: Box<Bool>) {
            let sent = Box([FileMessage]()), down = Box(false), bytes = Box(UInt64(0))
            var o = ViewerFiles.Options(downloadDir: dir.url.appendingPathComponent("in"), peer: "Gaming PC", permissions: p)
            o.keptClips = store
            let v = ViewerFiles(o, send: { [there] m, done in
                if case let .chunk(_, _, _, d) = m, bytes.with({ $0 += UInt64(d.count); return $0 }) > cut { down.with { $0 = true } }
                if !down.now { sent.with { $0.append(m) }; there.handle(m) }
                done?()
            }, canSendBulk: { true })
            there.connected { [weak v] m in if !down.now { v?.handle(m) } }
            there.identify(who)
            there.setCaps(caps)
            let first = Bool.random()
            if first { v.identify(who) }
            v.handle(.caps(flags: caps, maxTotalBytes: 1 << 30, maxFiles: 100))
            if !first { v.identify(who) }
            return (v, sent, down)
        }
        static func stop(_ v: ViewerFiles, lost: Bool) async { await withCheckedContinuation { c in v.stop(lost: lost) { c.resume() } } }
    }

    enum Again: String, CaseIterable { case lost, atOnce, onPurpose, cancelledAway, switchedOffAway, anotherComputer, noCopiedFiles, cantPaste, cantGoOn }

    @Test(arguments: Again.allCases) func theNextConnectionOfAWindow(_ how: Again) async throws {
        let w = try Window(), (v, _, down) = w.connect(cut: 1_000_000)
        v.announce([w.dir.url.appendingPathComponent("a")])
        try await FilesGoOnTests.eventually("it is announced") { w.there.current != nil }
        let list = try w.there.listing(gen: w.there.current!.gen, clip: 1).get(), got = PasteGoesOnTests.inBackground(w.there.reader(list, item: 0)!)
        try await FilesGoOnTests.eventually("the line breaks") { down.now }
        w.there.lost()
        if how == .atOnce { v.stop(lost: true) } else { await Window.stop(v, lost: how != .onPurpose) }
        if how == .cancelledAway { w.store.forget() }
        var caps = Self.caps, p: CloudPermissions?
        if how == .noCopiedFiles { p = CloudPermissions(control: true, clipboard: .toViewer, files: .both, audio: true) }
        if how == .cantPaste { caps &= ~FileMessage.capsPaste }
        if how == .cantGoOn { caps &= ~FileMessage.capsPasteResume }
        let new = w.connect(caps: how == .switchedOffAway ? 0 : caps, who: how == .anotherComputer ? Self.other : Self.me, p)
        if how == .lost || how == .atOnce {
            #expect(try await PasteGoesOnTests.done(got).get() == Self.big)
            new.v.announce([w.dir.url.appendingPathComponent("a")])
            #expect(new.sent.now.contains(.clip(clip: 2, items: 1)), "it counts on")
        } else {
            await Window.stop(new.v, lost: true)
            #expect(!new.sent.now.contains { if case .resume = $0 { true } else { false } })
            #expect(!w.store.waits(for: Self.me) && !w.store.waits(for: Self.other))
            w.there.disconnected()
            #expect(try await PasteGoesOnTests.failed(got) == .lost)
            // Nor does the one after that ask.
            let last = w.connect()
            await Window.stop(last.v, lost: false)
            #expect(last.sent.now.isEmpty)
        }
        await Window.stop(new.v, lost: false)
        #expect(!w.store.waits(for: Self.me), "it was ended on purpose")
    }

    enum Next: String, CaseIterable { case after, before, endedHere, anotherViewer, noCopiedFiles, noFilesAnyMore, onlyForFiles, unpaired, switchedOff }

    /// This Mac as the host: from one session of a viewer to the next. One after the other: they share the store, which keeps
    /// lists of only 4 viewers.
    @Test(.serialized, arguments: Next.allCases) func theNextSessionOfAViewer(_ how: Next) async throws {
        let d = try Dir(), file = try d.put("a", Self.small), key = Data((0..<32).map { _ in UInt8.random(in: 0...255) }), me = FilePeer(key: key)
        defer { SessionFiles.forgetKept(me) }
        let flags = FileMessage.capsSend | FileMessage.capsClip
        func session(_ flags: UInt32, _ peer: FilePeer, alone: Bool = false) -> (s: SessionFiles, said: Box<[FileMessage]>) {
            let said = Box([FileMessage]())
            let s = SessionFiles(sessionId: 0, viewerName: "test", config: HostFileConfig(), peer: peer, capsFlags: flags,
                                 folders: alone ? .init(alone: true, allowed: { true }, tell: { _, _ in }) : nil,
                                 send: { m, sent in said.with { $0.append(m) }; sent?() }, backlog: { 0 })
            s.isLocked = { false }
            return (s, said)
        }
        func stop(_ s: SessionFiles, lost: Bool) async { await withCheckedContinuation { c in s.stop(lost: lost) { c.resume() } } }
        func asks(_ s: SessionFiles, _ said: Box<[FileMessage]>, _ sha: Data) async throws -> UInt8 {
            said.with { $0 = [] }
            s.handle(.resume(id: 0xC000_0001, offer: sha, index: 0, offset: 0))
            var status: UInt8 = 255
            try await FilesGoOnTests.eventually("an answer") {
                for case let .resumeAt(0xC000_0001, st, "", 0, 0) in said.now { status = st }
                return status != 255
            }
            return status
        }
        let old = session(flags, me), copied = try #require(old.s.copied)
        #expect(old.s.capsFlags & FileMessage.capsPasteResume != 0)
        copied.announce([file])
        old.s.handle(.clipList(clip: 1))
        try await FilesGoOnTests.eventually("the list") { old.said.now.count == 2 }
        let sha = old.said.now[1].fingerprint
        if how != .before { await stop(old.s, lost: how != .endedHere) }
        if how == .unpaired { SessionFiles.forgetKept(me) }

        let new: (s: SessionFiles, said: Box<[FileMessage]>)
        switch how {
        case .anotherViewer: new = session(flags, FilePeer(key: key, user: "u"))
        case .noCopiedFiles: new = session(FileMessage.capsSend, me)
        case .noFilesAnyMore: SessionFiles.forgetKept(me); new = session(flags, me)
        case .onlyForFiles: new = session(FileMessage.capsFolders, me, alone: true)
        default: new = session(flags, me)
        }
        #expect((new.s.capsFlags & FileMessage.capsPasteResume != 0) == ![.noCopiedFiles, .onlyForFiles].contains(how))
        if how == .before {
            #expect(try await asks(new.s, new.said, sha) == FileStatus.later, "the last one still ends")
            await stop(old.s, lost: true)
        }
        if how == .switchedOff { new.s.copied?.revoke() }
        let goesOn = how == .after || how == .before
        #expect(try await asks(new.s, new.said, sha) == (goesOn ? 0 : FileStatus.nothing))
        if goesOn {
            new.s.handle(.clipFetch(id: 0xC000_0002, clip: 1, first: 0, offset: 49_000))
            try await FilesGoOnTests.eventually("the rest") { new.said.now.contains(.end(id: 0xC000_0002, index: 0, sha256: Self.sha(Self.small))) }
            #expect(new.said.now.contains(.chunk(id: 0xC000_0002, index: 0, offset: 49_000, data: Self.small[49_000...])))
        }
        await stop(new.s, lost: false)
        // A connection only for files changes nothing for the others.
        #expect(SessionFiles.keptClips.waits(for: me) == [.anotherViewer, .onlyForFiles].contains(how))
    }

    /// Both ways, and going on with a list is judged like asking for it.
    @Test func whatAManagedSessionAllows() {
        let hosts = FileMessage.fetchIdBits | 1, viewers = FileMessage.hostFetchIdBit | 1
        func p(_ clip: DataDirection, _ files: DataDirection, control: Bool = true) -> CloudPermissions { CloudPermissions(control: control, clipboard: clip, files: files, audio: true) }
        let cases: [(CloudPermissions, host: Bool, viewer: Bool)] = [
            (p(.both, .both), true, true), (p(.toViewer, .both), true, false), (p(.both, .toViewer), true, false), (p(.toHost, .both), false, true),
            (p(.both, .toHost), false, true), (p(.off, .both), false, false), (p(.both, .off), false, false), (p(.both, .both, control: false), true, false),
        ]
        for (p, host, viewer) in cases {
            for (id, ok) in [(hosts, host), (viewers, viewer)] {
                let ask = FileMessage.resume(id: id, offer: Data(count: 32), index: 0, offset: 0), at = { FileMessage.resumeAt(id: id, status: $0, detail: "", index: 0, offset: 0) }
                #expect(ManagedPermissions.fileAllowed(ask, p, fromViewer: true) == ok && ManagedPermissions.fileAllowed(at(0), p, fromViewer: false) == ok)
                #expect(ManagedPermissions.fileAllowed(at(FileStatus.nothing), p, fromViewer: false), "no can always be said")
                #expect(!ManagedPermissions.fileAllowed(ask, p, fromViewer: false) && !ManagedPermissions.fileAllowed(at(FileStatus.nothing), p, fromViewer: true))
                #expect(ManagedPermissions.fileAllowed(.clipFetch(id: id, clip: 1, first: 0, offset: 5), p, fromViewer: id == hosts) == ok)
            }
        }
    }
}
