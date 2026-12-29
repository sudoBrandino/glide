import CryptoKit
import Foundation

/// Files copied on the other computer, for programs on this Mac to paste. The same as `paste.rs`, whose
/// comments say more. The other side is `FileClipHost`.
///
/// The other computer only announces that files were copied. `listing` asks for names and sizes, and a
/// `Reader`, one per file, for contents; nothing is fetched before its first `read`. One fetch brings
/// consecutive files, so a `Reader` that is done leaves it to the one of the next file.
///
/// The last piece of every file is held back until its SHA-256 matches. So a broken connection, a cancel or
/// a changed file ends in a read error, never in a file that looks complete.
///
/// If the connection is lost, the lists that programs have are kept for a while (PROTOCOL.md §6.9). Their reads wait, and
/// go on with the next byte once the other computer has said that it still has the list.
public final class FilePaste: @unchecked Sendable {
    /// The end of the session that pastes.
    public enum End: Sendable {
        /// Files copied on the host (PROTOCOL.md §6.7).
        case viewer
        /// Files copied on the viewer's computer (§6.8).
        case host

        func isFetch(_ id: UInt32) -> Bool { self == .viewer ? FileMessage.isFetchId(id) : FileMessage.isHostFetchId(id) }
        var idBits: UInt32 { self == .viewer ? FileMessage.hostIdBit | FileMessage.hostFetchIdBit : FileMessage.hostFetchIdBit }
        var capsBit: UInt32 { self == .viewer ? FileMessage.capsClip : FileMessage.capsPaste }
    }

    public enum Failure: Error, Equatable {
        /// The connection ended, or the clip belongs to an earlier one.
        case lost
        case cancelled, timedOut
        /// The list isn't here yet (only from `listing`, which doesn't wait for ever).
        case waiting
        /// The contents don't match their SHA-256.
        case verify
        case failed(UInt8, String)
    }

    public enum Event: Equatable, Sendable {
        /// `current` changed.
        case changed
        case failed(String)
        /// The same in the middle of a file. The program that pastes may leave it there at its full size: Finder does with
        /// one of up to 8 MiB, from any network volume, and only this says that it isn't complete.
        case broken(String)
        case info(String)
        /// Something here pastes, and the other computer is connected but sends nothing (`quietText`).
        case quiet
        /// These files were pasted (for the audit).
        case pasted(files: Int, bytes: UInt64, names: [String])
    }

    /// What is pasted: a folder, or a file of the other side's list.
    struct Item: Equatable {
        /// Relative, with `/`; every part is safe (§6.3).
        var path: String
        /// Its place in that list; nil for a folder.
        var file: Int?
        var size: UInt64 = 0
        var mtimeMs: Int64 = 0
    }

    final class Listing: @unchecked Sendable {
        /// The connection it is good for. Under the lock of `FilePaste`, as all that changes here.
        fileprivate(set) var gen: Int
        let clip: UInt32
        /// What names it after a lost connection: the SHA-256 of its message. Nil: it doesn't go on.
        fileprivate var offer: Data?
        /// Why it can't be read any more, though it was kept or the connection is still there.
        fileprivate var over: Failure?
        /// Every folder before what is in it.
        let items: [Item]
        /// Size and item of every file, in the other side's order.
        let files: [(size: UInt64, item: Int)]
        init(gen: Int, clip: UInt32, items: [Item], files: [(size: UInt64, item: Int)]) { self.gen = gen; self.clip = clip; self.items = items; self.files = files }
    }

    /// Received data that may wait for the program that pastes.
    static let readAhead: UInt64 = 2 << 20
    static let maxFetches = 4, clipsKept = 4
    /// Unwanted files are received and dropped, instead of starting a new fetch, up to this size.
    static let skipMax: UInt64 = 1 << 20
    /// The numbers of clips that can go on. The upper bits say whose they are.
    static let clipMask: UInt32 = 0x3FFF_FFFF
    /// Most files in all lists that wait for the connection.
    var filesKept = 50_000
    /// Longest path of an item. The Mac's limit is 1024 bytes with the folder it goes to.
    static let pathMax = 700

    /// A fetch nobody reads from is ended after this long.
    var idleFetch: TimeInterval = 10
    /// The person hears that nothing arrives after this long.
    var quietAfter: TimeInterval = 5
    /// A read fails when nothing arrived for this long.
    var readTimeout: TimeInterval = 60
    var listingTimeout: TimeInterval = 20
    /// A list is kept this long without a connection, and a read waits this long for one.
    var keptFor: TimeInterval = 120, awayTimeout: TimeInterval = 60
    /// The other computer can't say yet whether a list goes on: it is asked again after this long.
    var askAgain: TimeInterval = 5
    /// A paste counts as moving for so long after its last data.
    var movesFor: TimeInterval = 3
    /// A failed listing is remembered this long: one paste may ask several times.
    var failureKept: TimeInterval = 2

    private enum ListingState {
        case new, requested(TimeInterval), ready(Listing), failed(TimeInterval, Failure)
    }

    private enum Piece { case data(Data), end(Data) }

    private struct Fetch {
        let id: UInt32
        let listing: Listing
        /// Where it starts.
        let first: Int, offset: UInt64
        /// Where the next message must continue.
        var rxIndex: Int, rxOffset: UInt64
        var queue: [Piece] = []
        /// The file at the front of the queue.
        var readIndex: Int
        var received: UInt64 = 0, consumed: UInt64 = 0, acked: UInt64 = 0
        var speed = FileTransferEngine.Speed()
        /// A `Reader` reads from it. Between two of them the queue is at the start of a file.
        var attached = true
        /// Why nothing more comes; reported once the queue is empty. The other side knows already.
        var failed: Failure?
        var active: TimeInterval, lastRx: TimeInterval
        /// How long the first data may take. The other side reads everything before `offset` again.
        var patience: TimeInterval
        var used = 0, usedBytes: UInt64 = 0, names: [String] = []
    }

    /// A list whose connection was lost.
    private struct Kept {
        let listing: Listing, until: TimeInterval
        /// The other computer was asked on this connection, or has asked.
        var asked = false
    }

    public let end: End
    private var limits: FileLimits
    /// Runs on any thread, never with the lock held.
    private let notify: @Sendable (Event) -> Void
    private let cond = NSCondition()
    /// Messages in their order. Nothing is sent with the lock held.
    private let out = DispatchQueue(label: "glide.files.paste", qos: .userInitiated)

    private var gen = 0
    private var send: ((FileMessage) -> Void)?
    private var negotiated = false, off = false
    private var announced: (id: UInt32, items: Int)?
    private var clips: [(id: UInt32, state: ListingState)] = []
    /// The lists that somebody here may still have, also of clips that are no longer in `clips`.
    private var lists: [Weak] = []
    private struct Weak { weak var listing: Listing? }
    /// Cancelled in Glide: the rest of that paste fails too, until the clip is pasted again.
    private var cancelled: Set<UInt32> = []
    private var fetches: [Fetch] = []
    private var lastFetch: UInt32 = 0
    private var lastFailure: (clip: UInt32, at: TimeInterval)?, lastQuiet: (clip: UInt32, at: TimeInterval)?
    private var ticking = false
    /// The other computer's side of this connection, once it is known.
    private var who: FilePeer?
    /// The host goes on with pastes.
    private var goesOn = false
    /// The oldest first. All of them are `keptWho`'s.
    private var kept: [Kept] = [], keptWho: FilePeer?
    private var expiring = false

    /// `end`: which end of the session this is.
    public init(_ end: End, limits: FileLimits, notify: @escaping @Sendable (Event) -> Void) {
        self.end = end; self.limits = limits; self.notify = notify
    }

    static func now() -> TimeInterval { ProcessInfo.processInfo.systemUptime }

    private func locked<R>(_ f: () throws -> R) rethrows -> R {
        cond.lock(); defer { cond.unlock() }
        return try f()
    }

    private func tell(_ e: Event) { out.async { [notify] in notify(e) } }
    private func post(_ m: FileMessage) { if let send { out.async { send(m) } } }

    // MARK: The session

    /// The number of this connection, for `ended`.
    @discardableResult
    public func connected(_ send: @escaping (FileMessage) -> Void) -> Int {
        locked {
            if self.send != nil { leave(lost: false) }
            self.send = send
            who = nil
            return gen
        }
    }

    /// Connection `n` ended. False: another one took its place, and nothing happens.
    public func ended(_ n: Int, lost: Bool) -> Bool {
        locked {
            guard gen == n else { return false }
            leave(lost: lost)
            return true
        }
    }

    /// Who is at the other end, before `setCaps`. What another one left is over.
    public func identify(_ peer: FilePeer) {
        locked {
            who = peer
            if keptWho != peer { forget(.lost) }
        }
    }

    /// The connection ended on purpose: every read fails, and nothing goes on.
    public func disconnected() { locked { leave(lost: false) } }

    /// The connection was lost. Reads wait for it, if the host goes on with pastes.
    public func lost() { locked { leave(lost: true) } }

    private func leave(lost: Bool) {
        if lost {
            let until = Self.now() + keptFor
            for case let (id, .ready(l)) in clips where goesOn && who != nil && l.offer != nil && id <= Self.clipMask && !cancelled.contains(id) {
                kept.append(Kept(listing: l, until: until))
                keptWho = who
            }
            for i in kept.indices { kept[i].asked = false }
            while kept.count > Self.clipsKept || kept.reduce(0, { $0 + $1.listing.files.count }) > filesKept { kept.removeFirst().listing.over = .lost }
        } else { forget(.lost) }
        gen += 1
        send = nil; who = nil; negotiated = false; goesOn = false
        clips = []; cancelled = []
        for i in fetches.indices.reversed() {
            // Now, while the session is there whose audit it belongs to. So nothing of it may be complete later either:
            // what no program has read yet is fetched again.
            tellUsed(i)
            fetches[i].queue = []
            fail(i, .lost, tell: nil)
        }
        cond.broadcast()
        if announced != nil { announced = nil; tell(.changed) }
        expire()
    }

    /// Nothing that was kept goes on.
    private func forget(_ why: Failure) {
        kept.forEach { $0.listing.over = why }
        kept = []; keptWho = nil
        cond.broadcast()
    }

    private func drop(_ i: Int) {
        kept.remove(at: i).listing.over = .lost
        cond.broadcast()
    }

    /// Ends in time what waits.
    private func expire() {
        let now = Self.now()
        while let i = kept.firstIndex(where: { $0.until <= now }) { drop(i) }
        guard !expiring, let next = kept.map(\.until).min() else { return }
        expiring = true
        out.asyncAfter(deadline: .now() + next - now + 0.01) { [weak self] in
            self?.locked { self?.expiring = false; self?.expire() }
        }
    }

    /// Something waits for the connection.
    public var waits: Bool { locked { !kept.isEmpty } }

    /// Runs `done` when everything that happened until now was told.
    public func flush(_ done: @escaping @Sendable () -> Void) { out.async(execute: done) }

    /// The limits of this connection.
    public func set(_ l: FileLimits) {
        locked {
            limits = l
            while let i = kept.firstIndex(where: { $0.listing.files.count > l.maxFiles || $0.listing.files.reduce(0) { $0 + $1.size } > l.maxTotalBytes }) { drop(i) }
        }
    }

    /// The host's FileCaps on this connection.
    public func setCaps(_ flags: UInt32) {
        locked {
            negotiated = flags & end.capsBit != 0
            goesOn = negotiated && flags & FileMessage.capsPasteResume != 0
            // A program that waits is told at once.
            guard goesOn else { return forget(.lost) }
            ask()
        }
    }

    /// Asks the host about every list that waits. Only the viewer asks.
    private func ask() {
        guard end == .viewer, goesOn else { return }
        for i in kept.indices where !kept[i].asked {
            kept[i].asked = true
            post(.resume(id: end.idBits | kept[i].listing.clip, offer: kept[i].listing.offer!, index: 0, offset: 0))
        }
    }

    /// Both sides have the list again, as if the connection had never been away.
    private func goOn(_ i: Int) {
        let l = kept.remove(at: i).listing
        l.gen = gen
        clips.insert((l.clip, .ready(l)), at: 0)
        cond.broadcast()
    }

    /// Where a list that a program has stands.
    private enum Standing { case good, waits, over(Failure) }
    private func standing(_ l: Listing) -> Standing {
        if let e = l.over { return .over(e) }
        if gen == l.gen, send != nil { return .good }
        return kept.contains { $0.listing === l } ? .waits : .over(.lost)
    }

    /// `clip` is the number of another copy now. A fetch names only the number, so nothing more may be fetched for a list
    /// that had it before: that would be files of the new one.
    private func replace(_ clip: UInt32) {
        let old = lists.compactMap(\.listing).filter { $0.clip == clip && $0.over == nil }
        guard !old.isEmpty else { return }
        let why = Failure.failed(FileStatus.sourceChanged, "")
        old.forEach { $0.over = why }
        stop(why) { f in old.contains { $0 === f.listing } }
    }

    /// Clipboard sync goes on or off (§5). Off ends every paste and forgets what was announced.
    public func turn(on: Bool) {
        locked {
            off = !on
            guard !on else { return }
            // A program that already has the list gets no further file of it.
            cancelled.formUnion(clips.map(\.id)); clips = []
            forget(.cancelled)
            stop(.cancelled)
            if announced != nil { announced = nil; tell(.changed) }
        }
    }

    /// What is on the other computer's clipboard.
    public struct Clip: Equatable, Sendable {
        let gen: Int, id: UInt32
        /// How many files and folders were copied.
        public let items: Int
    }
    public var current: Clip? { locked { announced.map { Clip(gen: gen, id: $0.id, items: $0.items) } } }

    /// Is `m` for this class rather than for the transfer engine?
    public func wants(_ m: FileMessage) -> Bool {
        switch m {
        case .clip, .clipListing: return true
        case let .chunk(id, _, _, _), let .end(id, _, _), let .cancel(id, _, _): return end.isFetch(id)
        case let .resume(id, _, _, _): return end == .host && end.isFetch(id)
        case let .resumeAt(id, _, _, _, _): return end == .viewer && end.isFetch(id)
        default: return false
        }
    }

    public func handle(_ m: FileMessage) {
        if case .clipListing = m { return listed(m) }
        locked {
            guard negotiated else { return }
            switch m {
            case let .clip(clip, items):
                guard !off else { return }
                if let i = kept.firstIndex(where: { $0.listing.clip == clip }) { drop(i) }
                if items > 0 {
                    replace(clip)
                    clips.removeAll { $0.id == clip }
                    clips.append((clip, .new))
                    if clips.count > Self.clipsKept { clips.removeFirst() }
                }
                if items > 0 || announced != nil {
                    // Every one becomes a thing on the pasteboard. Of more, the list isn't taken either, and that is told.
                    announced = items > 0 ? (clip, min(Int(clamping: items), max(1, limits.maxFiles))) : nil
                    tell(.changed)
                }
            case let .chunk(id, index, offset, data): chunk(id, Int(index), offset, data)
            case let .end(id, index, sha):
                guard let i = running(id) else { return }
                let at = fetches[i].rxIndex
                guard Int(index) == at, at < fetches[i].listing.files.count, fetches[i].listing.files[at].size == fetches[i].rxOffset else {
                    return fail(i, .failed(FileStatus.protocolError, "file end out of order"), tell: FileStatus.protocolError)
                }
                fetches[i].rxIndex += 1; fetches[i].rxOffset = 0
                fetches[i].lastRx = Self.now(); fetches[i].patience = readTimeout
                fetches[i].queue.append(.end(sha))
                cond.broadcast()
            case let .cancel(id, reason, detail):
                if let i = running(id) { fail(i, .failed(reason, detail), tell: nil) }
            case let .resume(id, offer, _, _):
                // One answer to everything that isn't here, so nobody learns what is.
                let i = goesOn ? kept.firstIndex { end.idBits | $0.listing.clip == id && $0.listing.offer == offer } : nil
                post(.resumeAt(id: id, status: i == nil ? FileStatus.nothing : FileStatus.ok, detail: "", index: 0, offset: 0))
                if let i { goOn(i) }
            case let .resumeAt(id, status, _, _, _):
                guard let i = kept.firstIndex(where: { $0.asked && end.idBits | $0.listing.clip == id }) else { return }
                switch status {
                case FileStatus.ok: goOn(i)
                case FileStatus.later:
                    let at = gen
                    out.asyncAfter(deadline: .now() + askAgain) { [weak self] in
                        self?.locked {
                            guard let self, self.gen == at, let i = self.kept.firstIndex(where: { self.end.idBits | $0.listing.clip == id }) else { return }
                            self.kept[i].asked = false
                            self.ask()
                        }
                    }
                default: drop(i)
                }
            default: break
            }
        }
    }

    /// The place of `clip` in `clips`, if the other computer was asked for its list.
    private func requested(_ clip: UInt32) -> Int? {
        clips.firstIndex { c in if c.id == clip, case .requested = c.state { true } else { false } }
    }

    /// The answer to `clipList`. A long list takes a while to check and to hash. Programs that read don't wait for that: it
    /// is done without the lock.
    private func listed(_ m: FileMessage) {
        guard case let .clipListing(clip, status, detail, total, files) = m,
              let (gen, limits, goesOn) = locked({ negotiated && requested(clip) != nil ? (gen, limits, goesOn) : nil }) else { return }
        let list = status == FileStatus.ok ? Self.listing(end, gen, clip, total, files, limits) : .failure(FileFailure(status, detail))
        if goesOn, case let .success(l) = list { l.offer = m.fingerprint }
        locked {
            guard self.gen == gen, let i = requested(clip) else { return }
            switch list {
            case let .success(l):
                clips[i].state = .ready(l)
                lists.removeAll { $0.listing == nil }
                lists.append(Weak(listing: l))
                if !detail.isEmpty { tell(.info(Self.short(detail))) }
            case let .failure(f):
                let e = Failure.failed(f.status, f.detail)
                clips[i].state = .failed(Self.now(), e)
                report(clip, e)
            }
            cond.broadcast()
        }
    }

    private func running(_ id: UInt32) -> Int? { fetches.firstIndex { $0.id == id && $0.failed == nil } }

    private func chunk(_ id: UInt32, _ index: Int, _ offset: UInt64, _ data: Data) {
        guard let i = running(id) else { return }
        let f = fetches[i], n = UInt64(data.count)
        let size = index < f.listing.files.count ? f.listing.files[index].size : 0
        let inOrder = index == f.rxIndex && offset == f.rxOffset && n > 0 && data.count <= FileMessage.chunkMax && offset <= size && n <= size - offset
        guard inOrder, f.received - f.consumed + n <= FileMessage.receiveQueueMax else {
            return fail(i, .failed(FileStatus.protocolError, inOrder ? "flow control ignored" : "data out of order"), tell: FileStatus.protocolError)
        }
        fetches[i].rxOffset += n
        fetches[i].received += n
        fetches[i].active = Self.now(); fetches[i].lastRx = fetches[i].active; fetches[i].patience = readTimeout
        // Tiny ones together, so that they don't cost more memory than their data.
        if case .data(var last)? = f.queue.last, last.count < 16 << 10, last.count + data.count <= FileMessage.chunkMax {
            last.append(data)
            fetches[i].queue[f.queue.count - 1] = .data(last)
        } else {
            fetches[i].queue.append(.data(data))
        }
        ack(i)
        cond.broadcast()
    }

    /// Acknowledges what arrived, as far as the read-ahead allows.
    private func ack(_ i: Int) {
        let f = fetches[i], acked = min(f.received, f.consumed + Self.readAhead)
        guard f.failed == nil, acked > f.acked, acked == f.received || acked - f.acked >= UInt64(FileMessage.chunkMax) / 4 else { return }
        fetches[i].acked = acked
        post(.ack(id: f.id, bytes: acked))
    }

    /// `file`: the one that was being read.
    private func report(_ clip: UInt32, _ e: Failure, file: String? = nil) {
        // The program that pastes goes on with the next file: one notice will do.
        if let l = lastFailure, l.clip == clip, Self.now() - l.at < 10 { return }
        guard let text = Self.text(e) ?? file.map({ _ in "Paste cancelled" }) else { return }
        lastFailure = (clip, Self.now())
        tell(file.map { .broken(Self.unfinished(text, $0)) } ?? .failed(text))
    }

    public static let quietText = "The other computer hasn't sent the copied files yet. If it's a Mac, it may be asking there whether Glide may read them"

    /// Once for a paste, also if it is of many files.
    private func quiet(_ clip: UInt32) {
        if let l = lastQuiet, l.clip == clip, Self.now() - l.at < 60 { return }
        lastQuiet = (clip, Self.now())
        tell(.quiet)
    }

    static func unfinished(_ text: String, _ file: String) -> String {
        "\(text)\(text.hasSuffix(".") ? "" : ".") If “\(short(file))” was left behind, it isn't complete."
    }

    /// Nil: the user did it.
    static func text(_ e: Failure) -> String? {
        let other = "the other computer"
        switch e {
        case .cancelled, .waiting, .failed(FileStatus.cancelled, _): return nil
        case .lost: return "Paste stopped: the connection to \(other) ended"
        case .timedOut: return "Paste stopped: \(other) stopped answering"
        case .verify: return "Paste stopped: a file arrived damaged"
        case let .failed(FileStatus.sourceChanged, d):
            return "Paste stopped: \(d.isEmpty ? "a file" : "“\(short(d))”") changed on \(other) since it was copied. Copy it again."
        case let .failed(s, d): return "Can't paste from \(other): \(d.isEmpty ? FileStatus.text(s) : short(d))"
        }
    }

    /// Text from the other side for a notice: one line, bounded, without control characters.
    private static func short(_ s: String) -> String {
        let clean = String(String.UnicodeScalarView(s.unicodeScalars.filter { $0.properties.generalCategory != .control }))
        return clean.count > 160 ? clean.prefix(160) + "…" : clean
    }

    /// Forgets a fetch. `last` tells the other side, unless it knows.
    private func close(_ i: Int, _ last: (Fetch) -> FileMessage) {
        tellUsed(i)
        let f = fetches.remove(at: i)
        if f.failed == nil { post(last(f)) }
        cond.broadcast()  // a reader may wait for a free place
    }

    /// The files of it that programs have, once.
    private func tellUsed(_ i: Int) {
        let f = fetches[i]
        if f.used > 0 { tell(.pasted(files: f.used, bytes: f.usedBytes, names: f.names)) }
        (fetches[i].used, fetches[i].usedBytes, fetches[i].names) = (0, 0, [])
    }

    private func closeDone(_ i: Int) { close(i) { .done(id: $0.id, files: UInt32($0.used)) } }

    /// Nothing more comes for a fetch: `e`, once what arrived is read.
    private func fail(_ i: Int, _ e: Failure, tell reason: UInt8?) {
        guard fetches[i].failed == nil else { return }
        if let reason {
            var detail = ""
            if case let .failed(_, d) = e { detail = d }
            post(.cancel(id: fetches[i].id, reason: reason, detail: detail))
        }
        fetches[i].failed = e
        if !fetches[i].attached, fetches[i].queue.isEmpty { close(i) { _ in fatalError("it failed") } }
        cond.broadcast()
    }

    /// Ends these fetches, and what arrived for them goes.
    private func stop(_ why: Failure, _ which: (Fetch) -> Bool = { _ in true }) {
        for i in fetches.indices.reversed() where which(fetches[i]) {
            fetches[i].queue = []
            fail(i, why, tell: FileStatus.cancelled)
        }
        cond.broadcast()
    }

    /// Ends every paste that is running (Cancel File Transfer). False: there was none.
    @discardableResult
    public func cancelAll() -> Bool {
        locked {
            let any = !fetches.isEmpty || !kept.isEmpty
            cancelled.formUnion(fetches.map(\.listing.clip))
            forget(.cancelled)
            stop(.cancelled)
            // So that it can be pasted again: a program that has the paths doesn't ask for them twice.
            if let a = announced, cancelled.contains(a.id) { tell(.changed) }
            return any
        }
    }

    public var busy: Bool { locked { !fetches.isEmpty } }

    /// Pastes that are moving right now (not a paused one, or a program that keeps a file open).
    public var progress: [FileTransferEngine.Progress] {
        locked {
            fetches.filter { $0.failed == nil && Self.now() - $0.active < movesFor }.map { f in
                .init(incoming: true, files: f.listing.files.count - f.first, done: f.offset + f.consumed,
                      total: f.listing.files[f.first...].reduce(0) { $0 + $1.size }, estimate: f.speed.estimate)
            }
        }
    }

    /// Ends fetches that nobody reads from, while there are any fetches.
    private func tick() {
        guard !ticking, !fetches.isEmpty else { return }
        ticking = true
        out.asyncAfter(deadline: .now() + min(1, idleFetch)) { [weak self] in
            self?.locked {
                guard let self else { return }
                self.ticking = false
                while let i = self.fetches.firstIndex(where: { !$0.attached && Self.now() - $0.active >= self.idleFetch }) { self.closeDone(i) }
                self.tick()
            }
        }
    }

    // MARK: The list

    /// Names and sizes of clip `clip` of connection `gen`: the start of a paste. Asks the other computer the
    /// first time, and waits for the answer, at most for `wait`. It may come later: then the next call has it.
    func listing(gen: Int, clip: UInt32, wait: TimeInterval = .infinity) -> Result<Listing, Failure> {
        locked {
            let until = Self.now() + wait
            while true {
                guard self.gen == gen, send != nil, let i = clips.firstIndex(where: { $0.id == clip }) else { return .failure(.lost) }
                switch clips[i].state {
                case let .ready(l):
                    cancelled.remove(clip)
                    return .success(l)
                case let .failed(at, e) where Self.now() - at < failureKept: return .failure(e)
                case .new, .failed:
                    clips[i].state = .requested(Self.now())
                    post(.clipList(clip: clip))
                case let .requested(at) where Self.now() - at >= listingTimeout:
                    clips[i].state = .failed(Self.now(), .timedOut)
                    report(clip, .timedOut)
                    return .failure(.timedOut)
                case .requested:
                    guard Self.now() < until else { return .failure(.waiting) }
                    _ = cond.wait(until: Date(timeIntervalSinceNow: min(0.5, listingTimeout, until - Self.now())))
                }
            }
        }
    }

    /// The other side's list, checked like an offer: names made safe, every folder before its files, and no two
    /// with a name that this Mac's disk takes for the same.
    static func listing(_ end: End, _ gen: Int, _ clip: UInt32, _ total: UInt64, _ files: [FileEntry], _ limits: FileLimits) -> Result<Listing, FileFailure> {
        let fromHost = end == .viewer
        let safe: [[String]]
        switch FileOffers.validate(id: fromHost ? FileMessage.hostIdBit | 1 : 1, total: total, files: files, limits: limits, fromHost: fromHost) {
        case let .failure(f): return .failure(f)
        case let .success(s): safe = s
        }
        // A file called `._name` would be taken for the attributes of `name`. By bytes: a letter may carry an accent.
        let rel = safe.map { $0.map { $0.utf8.starts(with: "._".utf8) ? "_" + $0 : $0 } }
        func tooDeep(_ name: String) -> Result<Listing, FileFailure> { .failure(FileFailure(FileStatus.badName, "“\(name)” is nested too deeply for a paste")) }
        // Before the folders are collected, whose paths add up.
        if let long = rel.first(where: { $0.reduce(-1) { $0 + $1.utf8.count + 1 } > pathMax }) { return tooDeep(long.last!) }
        func key(_ s: String) -> String { s.precomposedStringWithCanonicalMapping.lowercased() }
        // Folders that differ only in case are one: the first spelling wins.
        var folders: [String: String] = [:]
        for parts in rel {
            var k = "", path = ""
            for c in parts.dropLast() {
                if !k.isEmpty { k += "/"; path += "/" }
                k += key(c); path += c
                if let known = folders[k] { path = known } else { folders[k] = path }
            }
            // A real tree has far fewer.
            if folders.count > files.count * 8 + 1000 { return .failure(FileFailure(FileStatus.tooLarge, "too many folders")) }
        }
        var items: [Item] = [], places: [(size: UInt64, item: Int)] = []
        var listed: Set<String> = [], taken: Set<String> = [], suffix: [String: Int] = [:]
        for (i, (parts, e)) in zip(rel, files).enumerated() {
            var k = ""
            for c in parts.dropLast() {
                if !k.isEmpty { k += "/" }
                k += key(c)
                if listed.insert(k).inserted { items.append(Item(path: folders[k]!)) }
            }
            let name = parts.last!, dir = k.isEmpty ? "" : folders[k]! + "/"
            var path = dir + name
            let wanted = key(path)
            var at = wanted
            while taken.contains(at) || folders[at] != nil {
                suffix[wanted, default: 1] += 1
                path = dir + FileNames.withSuffix(name, suffix[wanted]!, isDir: false)
                at = key(path)
            }
            guard path.utf8.count <= pathMax else { return tooDeep(name) }
            taken.insert(at)
            places.append((e.size, items.count))
            items.append(Item(path: path, file: i, size: e.size, mtimeMs: e.mtimeMs))
        }
        return .success(Listing(gen: gen, clip: clip, items: items, files: places))
    }

    // MARK: Reading

    /// The contents of a file, or nil for a folder. Fetches nothing yet.
    func reader(_ l: Listing, item: Int) -> Reader? {
        l.items.indices.contains(item) ? l.items[item].file.map { Reader(self, l, $0) } : nil
    }

    /// The contents of one file, in order. For one thread at a time; `stop` from any.
    final class Reader: @unchecked Sendable {
        private let p: FilePaste
        private let listing: Listing
        private let index: Int
        let size: UInt64
        private var fetch: UInt32?
        private var hash = SHA256()
        /// Taken from the fetch, and handed out.
        private var taken: UInt64 = 0
        private(set) var position: UInt64 = 0
        private var piece = Data()
        /// The end of the file, until it is verified.
        private var held = Data()
        private var verified = false
        private var failed: Failure?
        /// Under the lock of `p`.
        private var stopped = false, gaveUp = false

        fileprivate init(_ p: FilePaste, _ l: Listing, _ index: Int) {
            self.p = p; listing = l; self.index = index; size = l.files[index].size
        }

        /// Closed before the end: whoever read it doesn't want the rest.
        deinit {
            guard let fetch else { return }
            p.locked { p.drop(fetch, FileStatus.cancelled) }
        }

        /// Nobody waits for it any more: a read that waits ends as cancelled.
        func stop() { p.locked { stopped = true; p.cond.broadcast() } }

        /// It took too long for the program that waits: a read that waits ends with why, and the person hears it.
        func giveUp() { p.locked { gaveUp = true; p.cond.broadcast() } }

        /// `count` bytes, fewer only at the end of the file. Waits for the network. After an error every further
        /// call fails the same way.
        func read(_ count: Int) throws -> Data {
            var d = Data()
            while true {
                let n = min(count - d.count, piece.count)
                d.append(piece.prefix(n)); piece = piece.dropFirst(n); position += UInt64(n)
                if d.count == count || (verified && piece.isEmpty) { return d }
                if let failed { throw failed }
                do { try next() } catch {
                    let e = error as? Failure ?? .lost
                    failed = e; held = Data()
                    throw e
                }
            }
        }

        /// Gets the next piece.
        private func next() throws {
            // Complete or not: decided under the lock, so that the end of the connection comes before it or after.
            let data: Data? = try p.locked {
                switch try step() {
                case let .data(d): return d
                case let .end(sha):
                    guard taken == size, Data(hash.finalize()) == sha else { throw end(.verify, FileStatus.verify) }
                    verified = true
                    finished()
                    return nil
                }
            }
            if let d = data {
                hash.update(data: d)
                taken += UInt64(d.count)
                if taken == size { held = d } else { piece = d }
            } else { piece = held; held = Data() }
        }

        /// With the lock held, which it gives up while it waits.
        private func step() throws -> Piece {
            let start = FilePaste.now()
            var since = start
            while true {
                if stopped { throw end(.cancelled, FileStatus.cancelled) }
                if gaveUp {
                    if case .waits = p.standing(listing) { throw end(.lost, FileStatus.cancelled) }
                    throw end(.timedOut, FileStatus.cancelled)
                }
                if fetch == nil {
                    switch p.standing(listing) {
                    case .good: fetch = try p.attach(listing, index, taken)
                    case .waits:
                        since = FilePaste.now()
                        if since - start >= p.awayTimeout { throw end(.lost, FileStatus.cancelled) }
                        _ = p.cond.wait(until: Date(timeIntervalSinceNow: min(0.5, p.awayTimeout)))
                        continue
                    case let .over(e): throw end(e, FileStatus.cancelled)
                    }
                }
                var last = since, patience = p.readTimeout
                if let fetch {
                    guard let i = p.fetches.firstIndex(where: { $0.id == fetch }) else { throw end(.lost, FileStatus.cancelled) }
                    while !p.fetches[i].queue.isEmpty {
                        let wanted = p.fetches[i].readIndex == index, piece = p.fetches[i].queue.removeFirst()
                        switch piece {
                        case let .data(d):
                            p.fetches[i].consumed += UInt64(d.count)
                            if p.end == .viewer { p.fetches[i].speed.confirm(p.fetches[i].consumed) }
                            p.fetches[i].active = FilePaste.now()
                            p.ack(i)
                        case .end: p.fetches[i].readIndex += 1
                        }
                        if wanted { return piece }
                    }
                    if let e = p.fetches[i].failed {
                        guard e == .lost else { throw end(e, FileStatus.cancelled) }
                        // It goes on with a new one, or it doesn't.
                        p.drop(fetch, FileStatus.cancelled)
                        self.fetch = nil
                        continue
                    }
                    last = max(since, p.fetches[i].lastRx)
                    patience = p.fetches[i].patience
                }
                if FilePaste.now() - last >= p.quietAfter { p.quiet(listing.clip) }
                if FilePaste.now() - last >= patience { throw end(.timedOut, FileStatus.cancelled) }
                _ = p.cond.wait(until: Date(timeIntervalSinceNow: min(0.5, p.readTimeout)))
            }
        }

        /// The file is complete: leaves the fetch to the next file, or ends it after the last one.
        private func finished() {
            guard let id = fetch, let i = p.fetches.firstIndex(where: { $0.id == id }) else { return }
            fetch = nil
            let top = FileNames.parts(listing.items[listing.files[index].item].path).first ?? ""
            p.fetches[i].used += 1
            p.fetches[i].usedBytes += size
            if p.fetches[i].names.last != top { p.fetches[i].names.append(top) }
            p.fetches[i].attached = false
            p.fetches[i].active = FilePaste.now()
            let f = p.fetches[i]
            if f.readIndex == f.listing.files.count || (f.failed != nil && f.queue.isEmpty) { p.closeDone(i) }
        }

        private func end(_ e: Failure, _ reason: UInt8) -> Failure {
            // Stopped: nobody reads it any more.
            p.report(listing.clip, e, file: stopped ? nil : FileNames.parts(listing.items[listing.files[index].item].path).last)
            if let id = fetch { p.drop(id, reason) }
            fetch = nil
            return e
        }
    }

    private func drop(_ id: UInt32, _ reason: UInt8) {
        if let i = fetches.firstIndex(where: { $0.id == id }) { close(i) { .cancel(id: $0.id, reason: reason, detail: "") } }
    }

    /// Takes over the fetch that comes to file `index` next, or starts one. Nil: too many are open. `offset`: where in
    /// that file to go on.
    private func attach(_ l: Listing, _ index: Int, _ offset: UInt64) throws -> UInt32? {
        func mine(_ f: Fetch) -> Bool { !f.attached && f.listing === l }
        let usable = fetches.indices.filter { i in
            let f = fetches[i]
            return offset == 0 && mine(f) && f.readIndex <= index && l.files[f.readIndex..<index].reduce(0) { $0 + $1.size } <= Self.skipMax
        }
        if let i = usable.max(by: { fetches[$0].readIndex < fetches[$1].readIndex }) {
            fetches[i].attached = true
            return fetches[i].id
        }
        guard !cancelled.contains(l.clip) else { throw Failure.cancelled }
        // What another fetch of this paste would bring next was skipped.
        while let i = fetches.firstIndex(where: { mine($0) && $0.readIndex < index }) { closeDone(i) }
        if fetches.count >= Self.maxFetches {
            guard let i = fetches.indices.filter({ !fetches[$0].attached }).min(by: { fetches[$0].active < fetches[$1].active }) else { return nil }
            closeDone(i)
        }
        lastFetch = end.isFetch(lastFetch &+ 1) ? lastFetch &+ 1 : end.idBits | 1
        post(.clipFetch(id: lastFetch, clip: l.clip, first: UInt32(index), offset: offset))
        let now = Self.now()
        // A slow disk reads 20 MB a second.
        fetches.append(Fetch(id: lastFetch, listing: l, first: index, offset: offset, rxIndex: index, rxOffset: offset, readIndex: index,
                             active: now, lastRx: now, patience: readTimeout + Double(offset) / 20e6))
        tick()
        return lastFetch
    }
}
