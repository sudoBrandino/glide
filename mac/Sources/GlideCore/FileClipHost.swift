import Darwin
import Foundation

/// Files copied on this Mac, for the other computer of a session to paste. Copying only announces
/// them. The other computer asks for the list, and then for contents, when something there pastes.
/// Independent of `FileTransferEngine`: up to `maxFetches` fetches run at once.
///
/// Used at both ends: by the host for a viewer (PROTOCOL.md §6.7) and by the viewer for the computer
/// it controls (§6.8). There the side that asks is the controlled one, so less is given away: see
/// `Peer.host`.
///
/// After a lost connection a paste goes on (§6.9): the lists that were read are kept for a moment (`KeptClips`), and once
/// the viewer has asked for them, the next connection gives the files again, from the middle of one too. The same as
/// `copied.rs`.
///
/// All state lives on `queue`, except the clip counter (`lock`).
public final class FileClipHost: @unchecked Sendable {
    /// The computer that pastes.
    public enum Peer: Sendable {
        case viewer
        /// Lists only what is on the clipboard now, or was listed before, and nothing more of a copy
        /// whose paste was cancelled here.
        case host

        public func isFetch(_ id: UInt32) -> Bool { self == .viewer ? FileMessage.isFetchId(id) : FileMessage.isHostFetchId(id) }
        var name: String { self == .viewer ? "the viewer" : "the other computer" }
    }

    public enum Event: Equatable {
        /// Something there started to read these files (only for `Peer.host`).
        case started(files: Int, bytes: UInt64)
        /// These files' contents were sent, whatever the viewer says about them: for the audit
        /// (`names`: their top-level files and folders). `partial`: only a part of this one file.
        case sent(files: Int, bytes: UInt64, names: [String], partial: Bool)
        /// The other computer says a program there read this many files to the end: for the user.
        case pasted(files: Int, bytes: UInt64)
        case failed(String)
        case info(String)
    }

    /// Fetches open at once, and copies remembered so that a running paste goes on (§6.7).
    public static let maxFetches = 4
    public static let clipsKept = 4
    /// The person is told again that a clip is being read, at the earliest after this many seconds.
    static let toldEvery = 10

    struct Clip {
        let id: UInt32
        let urls: [URL]
        /// Fixed when it is first asked for: every answer and every fetch sees the same files.
        var files: FileCollection?
        /// When the person was last told that they are being read, and from which file on.
        var told: (at: DispatchTime, from: Int)?
    }

    private final class Fetch {
        let id: UInt32
        let out: FileOutgoing
        let files: [FileSource]
        let first: Int
        var acked: UInt64 = 0
        var speed = FileTransferEngine.Speed()
        /// Every file was sent; only the viewer's FileDone or FileCancel is left.
        var allSent = false
        /// `.sent` was reported.
        var recorded = false
        init(id: UInt32, files c: FileCollection, first: Int, offset: UInt64) {
            self.id = id
            self.first = first
            files = c.files
            out = FileOutgoing(id: id, c, first: first, offset: offset, strict: true)
        }
        /// Something of it may be sent now.
        var isReady: Bool { !allSent && !out.isBehind && out.sent - acked + UInt64(FileMessage.chunkMax) <= FileMessage.sendWindow }
    }

    public let queue = DispatchQueue(label: "glide.fileclip", qos: .utility)
    public let limits: FileLimits
    let peer: Peer
    /// Sends a message to the viewer; `bulk` = a file chunk (low priority).
    /// Must call `listingSent` once a `clipListing` left the connection's send queue.
    public var send: (FileMessage, _ bulk: Bool) -> Void = { _, _ in }
    /// May a chunk be sent right now (no video backlog)? Polled.
    public var canSendBulk: () -> Bool = { true }
    public var onEvent: (Event) -> Void = { _ in }
    /// This computer is locked now. Then it gives no list and starts no fetch, whenever the files were
    /// copied. A fetch that runs already ends with the file it is at for `Peer.viewer` (§6.7), and goes
    /// on for `Peer.host` (§6.8). Set it before the first message; asked on `queue`.
    public var isLocked: () -> Bool = { false }

    private var clips: [Clip] = []
    private var fetches: [Fetch] = []
    /// Clips whose list is on its way out. Asking again gets no second copy: lists are long, and a
    /// viewer that reads slowly could make them pile up here.
    private var listing: Set<UInt32> = []
    /// Asked for again meanwhile: the answer may have arrived before this Mac knows that it left.
    private var askedAgain: Set<UInt32> = []
    /// What is on the clipboard now, and the copies whose paste was cancelled here (`Peer.host`).
    private var current: UInt32?
    private var cancelled: Set<UInt32> = []
    /// What the other computer sent and `queue` hasn't come to yet.
    let waiting: FileBacklog
    private var pumpScheduled = false, catchingUp = false
    /// Of earlier connections, until the viewer has asked for them, or the host has said that they go on. The oldest first.
    private var kept: [KeptClips.Waiting] = []
    private var expiring = false, askingSoon = false
    /// The host goes on with pastes.
    private var goesOn = false
    /// It can't say yet whether a list goes on: it is asked again after this long.
    var askAgain: TimeInterval = 5
    private var stopped = false
    private let lock = NSLock()
    private var lastClip: UInt32 = 0
    /// Where lists go when the connection is lost, and whose they are. `early`, `from`: the numbers up to `early` and those
    /// after `from` are this connection's own.
    private struct Link { let store: KeptClips, who: FilePeer, early: UInt32, from: UInt32 }
    private var linkValue: Link?
    private var progressSnapshot: [FileTransferEngine.Progress] = []

    public init(limits: FileLimits, peer: Peer = .viewer) {
        self.limits = limits; self.peer = peer
        waiting = FileBacklog(limits, transfers: Self.maxFetches)
    }

    /// Is `m` for this class rather than for the transfer engine?
    public static func wants(_ m: FileMessage, from peer: Peer = .viewer) -> Bool {
        switch m {
        case .clipList, .clipFetch: return true
        case let .ack(id, _), let .done(id, _), let .cancel(id, _, _): return peer.isFetch(id)
        // Only a viewer asks, only a host answers.
        case let .resume(id, _, _, _): return peer == .viewer && peer.isFetch(id)
        case let .resumeAt(id, _, _, _, _): return peer == .host && peer.isFetch(id)
        default: return false
        }
    }

    // MARK: Any thread

    public var progress: [FileTransferEngine.Progress] { lock.lock(); defer { lock.unlock() }; return progressSnapshot }

    /// The number of the last clip.
    var lastNumber: UInt32 { lock.withLock { lastClip } }
    private var link: Link? { lock.withLock { linkValue } }

    /// Who is at the other end. What earlier connections to it left in `store` goes on, and what this one leaves is kept
    /// there. Once for each connection, in either order with `setCaps`.
    public func goOn(from store: KeptClips, as who: FilePeer) {
        let last = store.enter(who, self)
        lock.withLock {
            linkValue = Link(store: store, who: who, early: lastClip, from: max(lastClip, last))
            lastClip = max(lastClip, last)
        }
        queue.async { [self] in ask() }
    }

    /// The host's FileCaps on this connection.
    public func setCaps(_ flags: UInt32) {
        queue.async { [self] in
            goesOn = flags & FileMessage.capsPasteResume != 0
            guard goesOn else { return forgetKept() }
            ask()
        }
    }

    /// Nothing goes on that earlier connections left.
    private func forgetKept() {
        kept = []
        if let link { link.store.forget(link.who, before: self) }
    }

    private func nextClip() -> UInt32 {
        lock.lock(); defer { lock.unlock() }
        lastClip = lastClip == .max ? 1 : lastClip + 1
        return lastClip
    }

    /// `urls` were copied. The message goes out on the calling thread, so it keeps its place among
    /// the clipboard messages sent from there.
    public func announce(_ urls: [URL]) {
        let id = nextClip()
        queue.async { [self] in
            clips.append(Clip(id: id, urls: urls))
            if kept.count + clips.count > Self.clipsKept {
                // Those that wait are older.
                if kept.isEmpty { cancelled.remove(clips.removeFirst().id) } else { kept.removeFirst() }
            }
            current = id
        }
        send(.clip(clip: id, items: UInt32(clamping: urls.count)), false)
    }

    /// Something else is on the clipboard now. Running pastes go on.
    public func withdraw() {
        queue.async { [self] in current = nil }
        send(.clip(clip: nextClip(), items: 0), false)
    }

    /// Clipboard sync was turned off: nothing copied until now can be read any more, running pastes
    /// included.
    public func revoke() {
        queue.async { [self] in
            forgetKept()
            for f in fetches { cancel(f) }
            clips.removeAll()
            cancelled.removeAll()
            current = nil
        }
    }

    public func handle(_ m: FileMessage) {
        guard waiting.enter(m) else { return }
        queue.async { [self] in
            waiting.leave(m)
            if !stopped { handleOnQueue(m) }
        }
    }

    /// Re-check the bulk gate now (a chunk left the connection's send queue).
    public func kick() { queue.async { [self] in pump() } }

    /// The list of `clip` left the connection's send queue.
    public func listingSent(_ clip: UInt32) {
        queue.async { [self] in
            listing.remove(clip)
            if askedAgain.remove(clip) != nil, !stopped { list(clip) }
        }
    }

    /// Cancel every fetch (the menu's Cancel File Transfer). Nothing of what was listed until now goes on after a lost
    /// connection.
    public func cancelAll() {
        queue.async { [self] in
            forgetKept()
            // Between two fetches of a paste none is open, and Cancel must hold then too.
            cancelled.formUnion(clips.filter { $0.files != nil }.map(\.id))
            for f in fetches { cancel(f) }
        }
    }

    private func cancel(_ f: Fetch) {
        send(.cancel(id: f.id, reason: FileStatus.cancelled, detail: "cancelled on the Mac"), false)
        end(f)
    }

    /// The connection is over. `lost`: not on purpose, so the lists that were read are kept for the next one, if both
    /// sides can go on. `done` runs once they are, and everything sent was reported.
    public func stop(lost: Bool = false, _ done: (() -> Void)? = nil) {
        queue.async { [self] in
            stopped = true
            for f in fetches { end(f) }
            if let link {
                if !lost { link.store.forget(link.who, before: self) }
                link.store.leave(self, lost && goesOn ? rest(link.store) : nil)
            }
            clips.removeAll()
            kept.removeAll()
            done?()
        }
    }

    // MARK: Queue

    private func handleOnQueue(_ m: FileMessage) {
        switch m {
        case let .clipList(clip): list(clip)
        case let .clipFetch(id, clip, first, offset):
            fetch(id, clip: clip, first: Int(first), offset: offset)
        case let .resume(id, offer, _, _): goOnAsAsked(id, offer)
        case let .resumeAt(id, status, _, _, _): answered(id, status)
        case let .ack(id, n):
            guard let f = fetches.first(where: { $0.id == id }) else { return }
            f.acked = max(f.acked, min(n, f.out.sent))
            if peer == .host { f.speed.confirm(f.acked) }
            publishProgress()
            pump()
        case let .done(id, n):
            if let f = fetches.first(where: { $0.id == id }) { end(f, pasted: Int(n)) }
        case let .cancel(id, reason, _):
            guard let f = fetches.first(where: { $0.id == id }) else { return }
            onEvent(.info("\(peer.name) stopped a paste (\(FileStatus.text(reason)))"))
            end(f)
        default: break
        }
    }

    private func list(_ id: UInt32) {
        guard listing.insert(id).inserted else { askedAgain.insert(id); return }
        // Asked again afterwards: a large folder takes a while to read, and its names stay here too.
        let answer = isLocked() ? nil : read(id)
        guard let answer, !isLocked() else {
            // Nobody here did anything, so this is no notice.
            send(.clipListing(clip: id, status: FileStatus.declined, detail: Self.locked, totalBytes: 0, files: []), false)
            return onEvent(.info("this computer is locked, the copied files weren't listed"))
        }
        // Only now, because a clip counts as listed from here on (`withheld`).
        if let files = answer.files, let i = clips.firstIndex(where: { $0.id == id }) { clips[i].files = files }
        send(answer.message, false)
        onEvent(answer.event)
    }

    /// The answer to a request for the list of clip `id`, and the files if there are any to paste.
    private func read(_ id: UInt32) -> (message: FileMessage, event: Event, files: FileCollection?) {
        func refuse(_ status: UInt8, _ why: String, _ event: Event? = nil) -> (message: FileMessage, event: Event, files: FileCollection?) {
            (.clipListing(clip: id, status: status, detail: why, totalBytes: 0, files: []), event ?? .failed("Copied files not pasted: \(why)"), nil)
        }
        let known = clips.first { $0.id == id }
        if peer == .host, let (status, why) = known.map({ withheld($0) }) ?? (FileStatus.nothing, Self.gone) {
            // Nobody here did anything, so this is no notice.
            return refuse(status, why, .info("a list of files copied earlier was refused (\(FileStatus.text(status)))"))
        }
        guard let clip = known else { return refuse(FileStatus.nothing, Self.gone) }
        let files: FileCollection
        if let known = clip.files { files = known } else {
            for u in clip.urls {
                var st = stat()
                guard lstat(u.path, &st) == 0 else { return refuse(FileStatus.nothing, "“\(u.lastPathComponent)” is no longer where it was copied") }
            }
            switch FileCollector.collect(clip.urls, limits: limits) {
            case let .failure(f): return refuse(f.status, f.detail)
            case let .success(c): files = c
            }
        }
        let note = Self.note(files)
        guard !files.files.isEmpty else { return refuse(FileStatus.nothing, note.isEmpty ? "only empty folders were copied" : note) }
        return (Self.listing(id, files),
                .info("\(peer.name) asked for the copied files: \(FileOffers.fileText(files.files.count)), \(FileOffers.byteText(files.total))" + (note.isEmpty ? "" : " (some left out)")),
                files)
    }

    /// What was left out.
    private static func note(_ c: FileCollection) -> String {
        guard !c.skipped.isEmpty else { return "" }
        return "Left out: " + c.skipped.prefix(3).joined(separator: ", ") + (c.skipped.count > 3 ? " and \(c.skipped.count - 3) more" : "")
    }

    /// How the other side hears of a list, always the same.
    private static func listing(_ clip: UInt32, _ c: FileCollection) -> FileMessage {
        .clipListing(clip: clip, status: FileStatus.ok, detail: note(c), totalBytes: c.total, files: c.files.map(\.entry))
    }

    private static let gone = "those files are no longer on the Mac clipboard"
    private static let locked = "The other computer is locked"

    /// Why the computer controlled from here gets nothing of `c` (§6.8, privacy 2 and 3).
    private func withheld(_ c: Clip) -> (UInt8, String)? {
        if cancelled.contains(c.id) { return (FileStatus.cancelled, "cancelled on the Mac") }
        return c.files == nil && c.id != current ? (FileStatus.nothing, Self.gone) : nil
    }

    // MARK: Going on after a lost connection (§6.9)

    /// What may go on: the lists that would still be read if the connection were there.
    private func rest(_ store: KeptClips) -> KeptClips.Rest {
        let until = store.deadline
        // A larger number has no name in `resume`.
        let read = clips.filter { $0.files != nil && $0.id & FileMessage.fetchIdBits == 0 && !cancelled.contains($0.id) }
        let all = kept + read.map { KeptClips.Waiting(clip: $0, sha256: Data(), until: until) }
        return .init(last: lastNumber, waiting: store.fitting(all).map { w in
            guard w.sha256.isEmpty, let files = w.clip.files else { return .init(clip: w.clip, sha256: w.sha256, until: w.until) }
            return .init(clip: w.clip, sha256: Self.listing(w.clip.id, files).fingerprint, until: w.until)
        })
    }

    /// Takes what earlier connections left. True: one of them isn't put away yet, and may still leave something.
    private func takeOver() -> Bool {
        guard let link else { return false }
        let (rest, later) = link.store.take(link.who, for: self)
        guard let rest else { return later }
        let last = lock.withLock { () -> UInt32 in defer { lastClip = max(lastClip, rest.last) }; return lastClip }
        // One that has a number of this connection by now is over at the other side too.
        kept += rest.waiting.filter { $0.clip.id > link.early && ($0.clip.id <= link.from || $0.clip.id > last) }
        while !kept.isEmpty, kept.count + clips.count > Self.clipsKept { kept.removeFirst() }
        expire()
        return later
    }

    /// Drops each list when its time is over.
    private func expire() {
        let now = KeptClips.now()
        kept.removeAll { $0.until <= now }
        guard !expiring, let next = kept.map(\.until).min() else { return }
        expiring = true
        queue.asyncAfter(wallDeadline: .now() + next - now + 0.01) { [weak self] in self?.expiring = false; self?.expire() }
    }

    private func name(_ w: KeptClips.Waiting) -> UInt32 { (peer == .viewer ? FileMessage.fetchIdBits : FileMessage.hostFetchIdBit) | w.clip.id }

    /// Viewer: asks the host about every list that waits.
    private func ask() {
        guard peer == .host, goesOn, !stopped else { return }
        if takeOver(), !askingSoon {
            askingSoon = true
            queue.asyncAfter(deadline: .now() + 0.05) { [weak self] in self?.askingSoon = false; self?.ask() }
        }
        for i in kept.indices where kept[i].asked == .no {
            kept[i].asked = .yes
            send(.resume(id: name(kept[i]), offer: kept[i].sha256, index: 0, offset: 0), false)
        }
    }

    /// Viewer: what the host says about list `id`.
    private func answered(_ id: UInt32, _ status: UInt8) {
        expire()
        guard let i = kept.firstIndex(where: { name($0) == id && $0.asked == .yes }) else { return }
        switch status {
        case FileStatus.ok: goesOn(i)
        case FileStatus.later:
            kept[i].asked = .later
            queue.asyncAfter(deadline: .now() + askAgain) { [weak self] in
                guard let self, let i = kept.firstIndex(where: { self.name($0) == id && $0.asked == .later }) else { return }
                kept[i].asked = .no
                ask()
            }
        default: kept.remove(at: i)
        }
    }

    /// Host: the viewer asks for a list. Whatever is wrong gets one answer, so nobody learns what is kept. Whether something
    /// may be sent is asked for each fetch.
    private func goOnAsAsked(_ id: UInt32, _ offer: Data) {
        let later = takeOver()
        expire()
        let i = kept.firstIndex { name($0) == id && $0.sha256 == offer }
        if let i { goesOn(i) }
        send(.resumeAt(id: id, status: i != nil ? FileStatus.ok : later ? FileStatus.later : FileStatus.nothing, detail: "", index: 0, offset: 0), false)
    }

    /// Both sides have the list again, as if the connection had never been away.
    private func goesOn(_ i: Int) {
        let c = kept.remove(at: i).clip
        clips.insert(c, at: clips.firstIndex { $0.id > c.id } ?? clips.count)
        onEvent(.info("pastes of files copied before the connection was lost go on"))
    }

    // MARK: Fetches

    private func fetch(_ id: UInt32, clip: UInt32, first: Int, offset: UInt64) {
        let refuse = { (status: UInt8, why: String) in self.send(.cancel(id: id, reason: status, detail: why), false) }
        guard peer.isFetch(id), !fetches.contains(where: { $0.id == id }) else { return refuse(FileStatus.protocolError, "bad fetch id") }
        guard !isLocked() else {
            refuse(FileStatus.declined, Self.locked)
            return onEvent(.info("this computer is locked, the copied files weren't sent"))
        }
        guard let at = clips.firstIndex(where: { $0.id == clip }), case let c = clips[at], let files = c.files, first < files.files.count else { return refuse(FileStatus.nothing, Self.gone) }
        guard offset <= files.files[first].entry.size else { return refuse(FileStatus.protocolError, "bad position") }
        if peer == .host, let (status, why) = withheld(c) { return refuse(status, why) }
        guard fetches.count < Self.maxFetches else { return refuse(FileStatus.busy, "too many pastes at once") }
        fetches.append(Fetch(id: id, files: files, first: first, offset: offset))
        // Once for all fetches of a paste, also when the other computer starts and cancels them again and again.
        // But never less than what it reads: if it comes back for more, the person hears of the whole clip.
        let told = c.told.flatMap { DispatchTime.now() < $0.at + .seconds(Self.toldEvery) ? $0.from : nil }
        if peer == .host, told.map({ first < $0 }) ?? true {
            // With an offset too it hears of the whole file: the rest may be fetched right after.
            let from = told == nil ? first : 0
            clips[at].told = (.now(), from)
            onEvent(.started(files: files.files.count - from, bytes: Self.size(files.files[from...])))
        }
        publishProgress()
        pump()
    }

    /// Send what the windows and the connection's backlog allow, one message per fetch in turn.
    private func pump() {
        catchUp()
        var sent = true
        while sent {
            sent = false
            for f in fetches where f.isReady {
                guard canSendBulk() else {
                    if !pumpScheduled {
                        pumpScheduled = true
                        queue.asyncAfter(deadline: .now() + .milliseconds(3)) { [weak self] in self?.pumpScheduled = false; self?.pump() }
                    }
                    return
                }
                if keepsBack(f) { sent = true; continue }
                do {
                    guard let m = try f.out.next() else { f.allSent = true; record(f); continue }
                    if case .chunk = m { send(m, true) } else { send(m, false) }
                    sent = true
                } catch {
                    fail(f, error)
                    sent = true
                }
            }
        }
    }

    /// Reads what the other side has already, for the hash. The start of a large file takes a while, so it is a piece of each
    /// fetch at a time: other fetches, and a cancel, have their turn meanwhile.
    private func catchUp() {
        for f in fetches where f.out.isBehind && !keepsBack(f) {
            do { _ = try f.out.catchUp() } catch { fail(f, error) }
        }
        guard !catchingUp, fetches.contains(where: \.out.isBehind) else { return }
        catchingUp = true
        queue.async { [weak self] in self?.catchingUp = false; self?.pump() }
    }

    /// Ends `f` if its next file may not be started. The file that is on its way when this computer gets locked may finish.
    /// What another computer pastes from its viewer arrives whole (§6.8).
    private func keepsBack(_ f: Fetch) -> Bool {
        guard peer == .viewer, f.out.startsFile, isLocked() else { return false }
        send(.cancel(id: f.id, reason: FileStatus.declined, detail: Self.locked), false)
        onEvent(.info("this computer was locked, the rest of the copied files wasn't sent"))
        end(f)
        return true
    }

    private func fail(_ f: Fetch, _ error: Error) {
        let e = error as? FileFailure ?? FileFailure(FileStatus.io, "\(error)")
        send(.cancel(id: f.id, reason: e.status, detail: e.detail), false)
        onEvent(.failed("Paste on \(peer.name) stopped: " + (e.status == FileStatus.sourceChanged ? "“\(e.detail)” changed since it was copied" : e.detail)))
        end(f)
    }

    /// Forget a fetch. `pasted`: how many files the viewer says were used. Its acknowledgements
    /// don't tell: it reads ahead of the program that pastes.
    private func end(_ f: Fetch, pasted: Int = 0) {
        fetches.removeAll { $0 === f }
        publishProgress()
        record(f)
        let used = f.files[f.first..<f.out.filesSent].prefix(pasted)
        if !used.isEmpty { onEvent(.pasted(files: used.count, bytes: Self.size(used))) }
    }

    /// Report what was sent, once.
    private func record(_ f: Fetch) {
        guard !f.recorded else { return }
        f.recorded = true
        for t in f.out.transferred { onEvent(.sent(files: t.files, bytes: t.bytes, names: t.names, partial: t.partial)) }
    }

    private static func size(_ files: ArraySlice<FileSource>) -> UInt64 { files.reduce(0) { $0 + $1.entry.size } }

    private func publishProgress() {
        let p = fetches.map { f in
            FileTransferEngine.Progress(incoming: false, files: f.files.count - f.first, done: f.acked, total: f.out.total, estimate: f.speed.estimate)
        }
        lock.lock(); progressSnapshot = p; lock.unlock()
    }
}
