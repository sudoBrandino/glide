import CryptoKit
import Foundation
@testable import GlideCore
import Testing

/// Pastes that go on after a lost connection (PROTOCOL.md §6.9), at the side that pastes.
@Suite struct PasteGoesOnTests {
    /// The other computer: a small sender that goes on, as Windows and Linux do.
    final class Sender: @unchecked Sendable {
        let files: [Data]
        /// What it answers to a `resume`. nil: nothing.
        var says: UInt8? = 0
        /// Sends only so many bytes of the contents on a connection.
        var stopsAfter = Int.max
        private let queue = DispatchQueue(label: "test.sender")
        private var to: ((FileMessage) -> Void)?
        private var left = Int.max
        private var runs: [(id: UInt32, file: Int, at: Int, sent: UInt64, acked: UInt64)] = []
        private(set) var asked: [FileMessage] = []

        init(_ sizes: [Int]) { files = sizes.enumerated().map { FilePasteTests.contents($0, $1) } }

        func listing(_ clip: UInt32) -> FileMessage {
            .clipListing(clip: clip, status: 0, detail: "", totalBytes: UInt64(files.reduce(0) { $0 + $1.count }),
                         files: files.enumerated().map { FileEntry(path: "f\($0)", size: UInt64($1.count), mtimeMs: 1) })
        }

        /// A new connection.
        func connect(_ to: @escaping (FileMessage) -> Void) { queue.sync { self.to = to; left = stopsAfter; runs = []; asked = [] } }
        func cut() { queue.sync { to = nil } }
        func announce(_ clip: UInt32) { queue.async { self.to?(.clip(clip: clip, items: UInt32(self.files.count))) } }
        func all() -> [FileMessage] { queue.sync { asked } }

        func handle(_ m: FileMessage) {
            queue.async { [self] in
                asked.append(m)
                switch m {
                case let .clipList(clip): to?(listing(clip))
                case let .resume(id, _, _, _): if let says { to?(.resumeAt(id: id, status: says, detail: "", index: 0, offset: 0)) }
                case let .clipFetch(id, _, first, offset): runs.append((id, Int(first), Int(offset), 0, 0)); pump()
                case let .ack(id, n):
                    if let i = runs.firstIndex(where: { $0.id == id }) { runs[i].acked = n; pump() }
                case let .cancel(id, _, _), let .done(id, _): runs.removeAll { $0.id == id }
                default: break
                }
            }
        }

        private func pump() {
            for i in runs.indices {
                while runs[i].file < files.count, runs[i].sent - runs[i].acked < 512 << 10 {
                    let r = runs[i], f = files[r.file], n = min(100_000, f.count - r.at)
                    if n > 0 {
                        guard left > 0 else { return }
                        left -= n
                        to?(.chunk(id: r.id, index: UInt32(r.file), offset: UInt64(r.at), data: f.subdata(in: r.at ..< r.at + n)))
                        runs[i].at += n; runs[i].sent += UInt64(n)
                    } else {
                        to?(.end(id: r.id, index: UInt32(r.file), sha256: Data(SHA256.hash(data: f))))
                        runs[i].file += 1; runs[i].at = 0
                    }
                }
            }
        }
    }

    static let me = FilePeer(key: Data([1]))
    static let caps = FileMessage.capsClip | FileMessage.capsPaste | FileMessage.capsPasteResume

    final class Rig: @unchecked Sendable {
        let there: Sender, paste: FilePaste, events = FilesGoOnTests.Box([FilePaste.Event]())
        init(_ sizes: [Int], end: FilePaste.End = .viewer, limits: FileLimits = FileLimits()) {
            there = Sender(sizes)
            paste = FilePaste(end, limits: limits) { [events] e in events.with { $0.append(e) } }
            paste.movesFor = 60  // however busy this computer is
        }
        deinit { paste.disconnected() }

        func connect(_ who: FilePeer = PasteGoesOnTests.me, caps: UInt32 = PasteGoesOnTests.caps) {
            there.connect { [paste] m in if let m = try? FileMessage.decode(m.encoded) { paste.handle(m) } }
            paste.connected { [there] m in there.handle(m) }
            paste.identify(who)
            paste.setCaps(caps)
        }
        func lose() { there.cut(); paste.lost() }

        func list(_ clip: UInt32 = 1) async throws -> FilePaste.Listing {
            there.announce(clip)
            try await FilesGoOnTests.eventually("it is announced") { self.paste.current?.id == clip }
            return try paste.listing(gen: paste.current!.gen, clip: clip).get()
        }
        func reader(_ l: FilePaste.Listing, _ i: Int = 0) -> FilePaste.Reader { paste.reader(l, item: i)! }

        /// The host says which lists it still has.
        func hostAsked(_ l: FilePaste.Listing) -> UInt8? {
            let id = FileMessage.hostFetchIdBit | l.clip
            #expect(paste.wants(.resume(id: id, offer: Data(), index: 0, offset: 0)))
            paste.handle(.resume(id: id, offer: there.listing(l.clip).fingerprint, index: 0, offset: 0))
            return answers().last
        }
        func answers() -> [UInt8] { flushed(); return there.all().compactMap { if case let .resumeAt(_, s, _, 0, 0) = $0 { s } else { nil } } }
        func resumes() -> Int { flushed(); return there.all().filter { if case .resume = $0 { true } else { false } }.count }
        func fetches() -> [[UInt64]] { flushed(); return there.all().compactMap { if case let .clipFetch(_, _, first, offset) = $0 { [UInt64(first), offset] } else { nil } } }
        func flushed() { let s = DispatchSemaphore(value: 0); paste.flush { s.signal() }; s.wait() }
        var pasted: [FilePaste.Event] { events.now.filter { if case .pasted = $0 { true } else { false } } }
    }

    /// Reads all of it on a thread of its own.
    static func inBackground(_ r: FilePaste.Reader) -> FilesGoOnTests.Box<Result<Data, any Error>?> {
        let b = FilesGoOnTests.Box<Result<Data, any Error>?>(nil)
        Thread.detachNewThread { let got = Result { try FilePasteTests.all(r) }; b.with { $0 = got } }
        return b
    }

    static func done(_ b: FilesGoOnTests.Box<Result<Data, any Error>?>) async throws -> Result<Data, any Error> {
        try await FilesGoOnTests.eventually("the read ends") { b.now != nil }
        return try #require(b.now)
    }
    static func failed(_ b: FilesGoOnTests.Box<Result<Data, any Error>?>) async throws -> FilePaste.Failure? {
        if case let .failure(e) = try await done(b) { return e as? FilePaste.Failure }
        return nil
    }

    @Test(arguments: [FilePaste.End.viewer, .host]) func inTheMiddleOfAFile(end: FilePaste.End) async throws {
        let r = Rig([3_000_000, 50], end: end)
        r.there.stopsAfter = 1_000_000
        r.connect()
        let l = try await r.list(), got = Self.inBackground(r.reader(l))
        try await FilesGoOnTests.eventually("a part of it is there") { r.paste.progress.first?.done == 1_000_000 }
        r.lose()
        #expect(r.paste.current == nil && r.paste.waits, "nothing new can be pasted meanwhile")
        try await Task.sleep(nanoseconds: 100_000_000)
        #expect(got.now == nil, "it waits")
        r.there.stopsAfter = .max
        r.connect()
        if end == .host { #expect(r.hostAsked(l) == 0) }
        #expect(try await Self.done(got).get() == r.there.files[0])
        #expect(r.fetches() == [[0, 1_000_000]], "from the next byte on")
        // Another program, with paths from before: the next file.
        #expect(try FilePasteTests.all(r.reader(l, 1)) == r.there.files[1])
        r.flushed()
        #expect(!r.paste.waits)
        #expect(r.events.now.allSatisfy { switch $0 { case .failed, .broken: false; default: true } }, "nobody hears of an error")
        #expect(r.pasted == [.pasted(files: 2, bytes: 3_000_050, names: ["f0", "f1"])] || r.pasted.count == 2)
    }

    /// Everything arrived but the last message, which says that the file is right.
    @Test func atTheEndOfAFile() async throws {
        let r = Rig([200_000])
        r.connect()
        let l = try await r.list()
        r.there.connect { [paste = r.paste] m in if case .end = m { return }; paste.handle(m) }
        let got = Self.inBackground(r.reader(l))
        try await FilesGoOnTests.eventually("all of it is there") { r.paste.progress.first?.done == 200_000 }
        r.lose()
        #expect(got.now == nil)
        r.connect()
        #expect(try await Self.done(got).get() == r.there.files[0])
        #expect(r.fetches() == [[0, 200_000]])
    }

    /// The file is another one now, and the sender didn't notice.
    @Test func aFileMadeOfTwoIsNeverComplete() async throws {
        let r = Rig([1_000_000]), other = Sender([1_000_000])
        r.there.stopsAfter = 300_000
        r.connect()
        let l = try await r.list(), got = Self.inBackground(r.reader(l))
        try await FilesGoOnTests.eventually("a part of it is there") { r.paste.progress.first?.done == 300_000 }
        r.lose()
        r.there.stopsAfter = .max
        r.there.connect { [paste = r.paste] m in
            if case let .end(id, i, _) = m { return paste.handle(.end(id: id, index: i, sha256: Data(SHA256.hash(data: other.files[0] + [1])))) }
            paste.handle(m)
        }
        r.paste.connected { [there = r.there] in there.handle($0) }
        r.paste.identify(Self.me)
        r.paste.setCaps(Self.caps)
        #expect(try await Self.failed(got) == .verify)
    }

    enum Back: String, CaseIterable {
        case hostCantGoOn, listIsGone, anotherComputer, anotherUser, cancelled, switchedOff, onPurpose, noPastes, smallerLimits, newClipWithThatNumber
    }

    /// The read ends at once, not when a time is over.
    @Test(arguments: Back.allCases) func whereItDoesntGoOn(_ how: Back) async throws {
        let r = Rig([1_000_000])
        r.there.stopsAfter = 300_000
        r.connect()
        let l = try await r.list(), got = Self.inBackground(r.reader(l))
        try await FilesGoOnTests.eventually("a part of it is there") { r.paste.progress.first?.done == 300_000 }
        r.lose()
        #expect(r.paste.waits)
        let t0 = FilePaste.now()
        switch how {
        case .hostCantGoOn: r.connect(caps: FileMessage.capsClip)
        case .listIsGone: r.there.says = FileStatus.nothing; r.connect()
        case .anotherComputer: r.connect(FilePeer(key: Data([2])))
        case .anotherUser: r.connect(FilePeer(key: Data([1]), user: "u"))
        case .cancelled: #expect(r.paste.cancelAll())
        case .switchedOff: r.paste.turn(on: false)
        case .onPurpose: r.paste.disconnected()
        case .noPastes: r.connect(caps: FileMessage.capsPasteResume)
        case .smallerLimits: r.paste.set(FileLimits(maxTotalBytes: 999_999))
        case .newClipWithThatNumber: r.there.says = nil; r.connect(); r.there.announce(1)
        }
        #expect(try await Self.failed(got) == ([.cancelled, .switchedOff].contains(how) ? .cancelled : .lost))
        #expect(FilePaste.now() - t0 < 5)
        #expect(!r.paste.waits)
        #expect(r.fetches().allSatisfy { $0[1] == 0 })  // the first one, where nobody has connected since
        // Nor later.
        if how != .switchedOff {
            r.paste.lost()
            r.there.says = 0
            r.connect()
            #expect(r.resumes() == 0)
            #expect(throws: FilePaste.Failure.self) { try r.reader(l).read(1) }
        }
    }

    /// An older host: as before, at once.
    @Test func withoutTheBitNothingWaits() async throws {
        let r = Rig([1_000_000])
        r.there.stopsAfter = 300_000
        r.connect(caps: FileMessage.capsClip)
        let l = try await r.list(), got = Self.inBackground(r.reader(l))
        try await FilesGoOnTests.eventually("a part of it is there") { r.paste.progress.first?.done == 300_000 }
        r.lose()
        #expect(try await Self.failed(got) == .lost)
        #expect(!r.paste.waits)
        r.connect()
        #expect(r.resumes() == 0)
    }

    @Test func nobodyWaitsForEver() async throws {
        let r = Rig([1_000_000])
        r.paste.awayTimeout = 0.3
        r.connect()
        let l = try await r.list()
        r.lose()
        let t0 = FilePaste.now()
        #expect(throws: FilePaste.Failure.lost) { try r.reader(l).read(1) }
        #expect((0.3 ..< 3).contains(FilePaste.now() - t0))
        #expect(r.paste.waits, "the next connection may still have it")
    }

    @Test func theListIsDroppedInTime() async throws {
        let r = Rig([10])
        r.paste.keptFor = 0.3
        r.connect()
        let l = try await r.list(), got = { r.lose(); return Self.inBackground(r.reader(l)) }()
        #expect(try await Self.failed(got) == .lost)
        #expect(!r.paste.waits)
        // A connection that says nothing gives no more time.
        r.connect()
        _ = try await r.list(2)
        r.paste.keptFor = 1
        r.lose()
        r.there.says = nil
        for _ in 0..<4 { r.connect(); r.lose(); try await Task.sleep(nanoseconds: 100_000_000) }
        try await FilesGoOnTests.eventually("it is dropped") { !r.paste.waits }
    }

    @Test func itAsksAgainWhenTheHostCantSayYet() async throws {
        let r = Rig([10])
        r.paste.askAgain = 0.1
        r.connect()
        let l = try await r.list()
        r.lose()
        r.there.says = FileStatus.later
        r.connect()
        try await FilesGoOnTests.eventually("it asks again") { r.resumes() >= 2 }
        r.there.says = 0
        #expect(try FilePasteTests.all(r.reader(l)) == r.there.files[0])
    }

    /// Only lists that a program has asked for, and only a few.
    @Test func whatIsKept() async throws {
        let r = Rig([1, 1, 1])
        r.connect()
        r.there.announce(9)
        try await FilesGoOnTests.eventually("it is announced") { r.paste.current?.id == 9 }
        r.lose()
        #expect(!r.paste.waits, "nobody has asked which files those are")
        r.connect()
        _ = try await r.list(FilePaste.clipMask + 1)
        r.lose()
        #expect(!r.paste.waits, "that number leaves no room for whose it is")
        r.paste.filesKept = 6
        r.connect()
        var l: [FilePaste.Listing] = []
        for c in 1...3 { l.append(try await r.list(UInt32(c))) }
        r.lose()
        r.connect()
        #expect(r.resumes() == 2)
        #expect(throws: FilePaste.Failure.lost) { try r.reader(l[0]).read(1) }
        #expect(try r.reader(l[1]).read(1).count == 1 && r.reader(l[2]).read(1).count == 1)
    }

    /// The host answers 11 to everything that it doesn't have, whatever is wrong.
    @Test func theHostGivesNothingAway() async throws {
        let r = Rig([10], end: .host)
        r.connect()
        let l = try await r.list(), right = r.there.listing(1).fingerprint
        r.lose()
        r.connect()
        for (id, offer) in [(FileMessage.hostFetchIdBit | 2, right), (FileMessage.hostFetchIdBit | 1, Data(count: 32))] {
            r.paste.handle(.resume(id: id, offer: offer, index: 0, offset: 0))
        }
        #expect(r.answers() == [11, 11])
        #expect(!r.paste.wants(.resume(id: 0xC000_0001, offer: right, index: 0, offset: 0)), "not its own")
        #expect(r.hostAsked(l) == 0)
        #expect(r.hostAsked(l) == 11, "once")
        #expect(r.resumes() == 0, "a host never asks")
    }

    /// The audit of a session gets everything before the session is over.
    @Test func whatWasPastedIsToldAtOnce() async throws {
        for lost in [true, false] {
            let r = Rig([10, 3_000_000])
            r.connect()
            let l = try await r.list()
            _ = try FilePasteTests.all(r.reader(l))
            let next = r.reader(l, 1)
            _ = try next.read(10)
            #expect(r.pasted.isEmpty)
            let n = r.paste.connected { _ in }  // another connection took over
            r.flushed()
            #expect(r.pasted == [.pasted(files: 1, bytes: 10, names: ["f0"])])
            #expect(!r.paste.ended(n - 1, lost: lost), "the earlier one ends nothing any more")
            #expect(r.paste.ended(n, lost: lost))
            withExtendedLifetime(next) {}
        }
    }

    /// A viewer may say any number. Each becomes a thing on this Mac's pasteboard.
    @Test func noMoreIsAnnouncedThanCanBePasted() async throws {
        let r = Rig([1], limits: FileLimits(maxFiles: 5))
        r.connect()
        r.paste.handle(.clip(clip: 1, items: .max))
        #expect(r.paste.current?.items == 5)
    }

    // MARK: From one session of a viewer to the next

    final class Thing {}

    @Test func theNextSessionTakesIt() {
        let ended = FilesGoOnTests.Box(0), kept = KeptPastes<Thing> { _ in ended.with { $0 += 1 } }
        let (a, b, c) = (Thing(), Thing(), Thing()), who = Self.me
        let p = kept.take(who, by: a) { Thing() }
        #expect(kept.take(FilePeer(key: Data([1]), user: "u"), by: c) { Thing() } !== p, "another user has their own")
        // Back before the old one has ended.
        #expect(kept.take(who, by: b) { Thing() } === p)
        #expect(!kept.leave(p, by: a, keep: false) && ended.now == 0, "so that has nothing to end any more")
        #expect(kept.leave(p, by: b, keep: true) && ended.now == 0)
        #expect(kept.take(who, by: a) { Thing() } === p)
        #expect(kept.leave(p, by: a, keep: false) && ended.now == 1)
        #expect(kept.take(who, by: a) { Thing() } !== p)
    }

    @Test func nothingGoesOnThatWasForgotten() {
        let ended = FilesGoOnTests.Box(0), kept = KeptPastes<Thing> { _ in ended.with { $0 += 1 } }
        let (a, b) = (Thing(), Thing())
        let p = kept.take(Self.me, by: a) { Thing() }
        kept.forget(FilePeer(key: Data([2])))
        kept.forget(Self.me)
        #expect(ended.now == 0, "a session has it")
        #expect(kept.take(Self.me, by: b) { Thing() } !== p)
        #expect(kept.leave(p, by: a, keep: true) && ended.now == 1, "and it ends with that")
        let q = kept.take(Self.me, by: b) { Thing() }
        kept.leave(q, by: b, keep: true)
        kept.forget()
        #expect(ended.now == 2)
    }

    @Test func aFewAndNotForLong() async throws {
        let ended = FilesGoOnTests.Box(0), kept = KeptPastes<Thing>(keepFor: 0.3) { _ in ended.with { $0 += 1 } }
        let s = Thing()
        for k in UInt8(0)..<5 { kept.leave(kept.take(FilePeer(key: Data([k])), by: s) { Thing() }, by: s, keep: true) }
        #expect(ended.now == 1, "the oldest")
        try await FilesGoOnTests.eventually("the time is over") { ended.now == 5 }
    }
}
