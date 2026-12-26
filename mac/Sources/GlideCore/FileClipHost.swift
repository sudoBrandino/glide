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

    private struct Clip {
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
        /// Bytes from `first` on. Added up once: every acknowledgement shows how far it is.
        let total: UInt64
        var acked: UInt64 = 0
        /// Every file was sent; only the viewer's FileDone or FileCancel is left.
        var allSent = false
        /// `.sent` was reported.
        var recorded = false
        init(id: UInt32, files c: FileCollection, first: Int) {
            self.id = id
            self.first = first
            files = c.files
            total = FileClipHost.size(c.files[first...])
            out = FileOutgoing(id: id, c, first: first, strict: true)
        }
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
    private var pumpScheduled = false
    private var stopped = false
    private let lock = NSLock()
    private var lastClip: UInt32 = 0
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
        default: return false
        }
    }

    // MARK: Any thread

    public var progress: [FileTransferEngine.Progress] { lock.lock(); defer { lock.unlock() }; return progressSnapshot }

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
            if clips.count > Self.clipsKept { cancelled.remove(clips.removeFirst().id) }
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

    /// Cancel every fetch (the menu's Cancel File Transfer).
    public func cancelAll() {
        queue.async { [self] in
            // Between two fetches of a paste none is open, and Cancel must hold then too.
            if peer == .host { cancelled.formUnion(clips.filter { $0.files != nil }.map(\.id)) }
            for f in fetches { cancel(f) }
        }
    }

    private func cancel(_ f: Fetch) {
        send(.cancel(id: f.id, reason: FileStatus.cancelled, detail: "cancelled on the Mac"), false)
        end(f)
    }

    /// The session ended. `done` runs once everything sent was reported.
    public func stop(_ done: (() -> Void)? = nil) {
        queue.async { [self] in
            stopped = true
            for f in fetches { end(f) }
            clips.removeAll()
            done?()
        }
    }

    // MARK: Queue

    private func handleOnQueue(_ m: FileMessage) {
        switch m {
        case let .clipList(clip): list(clip)
        case let .clipFetch(id, clip, first, offset):
            // Only for a paste that goes on (§6.9), and nothing copied on this Mac does yet.
            guard offset == 0 else { return send(.cancel(id: id, reason: FileStatus.protocolError, detail: "bad position"), false) }
            fetch(id, clip: clip, first: Int(first))
        case let .ack(id, n):
            guard let f = fetches.first(where: { $0.id == id }) else { return }
            f.acked = max(f.acked, min(n, f.out.sent))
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
        var note = ""
        if !files.skipped.isEmpty {
            note = "Left out: " + files.skipped.prefix(3).joined(separator: ", ") + (files.skipped.count > 3 ? " and \(files.skipped.count - 3) more" : "")
        }
        guard !files.files.isEmpty else { return refuse(FileStatus.nothing, note.isEmpty ? "only empty folders were copied" : note) }
        return (.clipListing(clip: id, status: FileStatus.ok, detail: note, totalBytes: files.total, files: files.files.map(\.entry)),
                .info("\(peer.name) asked for the copied files: \(FileOffers.fileText(files.files.count)), \(FileOffers.byteText(files.total))" + (note.isEmpty ? "" : " (some left out)")),
                files)
    }

    private static let gone = "those files are no longer on the Mac clipboard"
    private static let locked = "The other computer is locked"

    /// Why the computer controlled from here gets nothing of `c` (§6.8, privacy 2 and 3).
    private func withheld(_ c: Clip) -> (UInt8, String)? {
        if cancelled.contains(c.id) { return (FileStatus.cancelled, "cancelled on the Mac") }
        return c.files == nil && c.id != current ? (FileStatus.nothing, Self.gone) : nil
    }

    private func fetch(_ id: UInt32, clip: UInt32, first: Int) {
        let refuse = { (status: UInt8, why: String) in self.send(.cancel(id: id, reason: status, detail: why), false) }
        guard peer.isFetch(id), !fetches.contains(where: { $0.id == id }) else { return refuse(FileStatus.protocolError, "bad fetch id") }
        guard !isLocked() else {
            refuse(FileStatus.declined, Self.locked)
            return onEvent(.info("this computer is locked, the copied files weren't sent"))
        }
        guard let at = clips.firstIndex(where: { $0.id == clip }), case let c = clips[at], let files = c.files, first < files.files.count else { return refuse(FileStatus.nothing, Self.gone) }
        if peer == .host, let (status, why) = withheld(c) { return refuse(status, why) }
        guard fetches.count < Self.maxFetches else { return refuse(FileStatus.busy, "too many pastes at once") }
        fetches.append(Fetch(id: id, files: files, first: first))
        // Once for all fetches of a paste, also when the other computer starts and cancels them again and again.
        // But never less than what it reads: if it comes back for more, the person hears of the whole clip.
        let told = c.told.flatMap { DispatchTime.now() < $0.at + .seconds(Self.toldEvery) ? $0.from : nil }
        if peer == .host, told.map({ first < $0 }) ?? true {
            let from = told == nil ? first : 0
            clips[at].told = (.now(), from)
            onEvent(.started(files: files.files.count - from, bytes: Self.size(files.files[from...])))
        }
        publishProgress()
        pump()
    }

    /// Send what the windows and the connection's backlog allow, one message per fetch in turn.
    private func pump() {
        var sent = true
        while sent {
            sent = false
            for f in fetches where !f.allSent && f.out.sent - f.acked + UInt64(FileMessage.chunkMax) <= FileMessage.sendWindow {
                guard canSendBulk() else {
                    if !pumpScheduled {
                        pumpScheduled = true
                        queue.asyncAfter(deadline: .now() + .milliseconds(3)) { [weak self] in self?.pumpScheduled = false; self?.pump() }
                    }
                    return
                }
                // The file that is on its way when this computer gets locked may finish. What another
                // computer pastes from its viewer arrives whole (§6.8).
                if peer == .viewer, f.out.startsFile, isLocked() {
                    send(.cancel(id: f.id, reason: FileStatus.declined, detail: Self.locked), false)
                    onEvent(.info("this computer was locked, the rest of the copied files wasn't sent"))
                    end(f)
                    sent = true
                    continue
                }
                do {
                    guard let m = try f.out.next() else { f.allSent = true; record(f); continue }
                    if case .chunk = m { send(m, true) } else { send(m, false) }
                    sent = true
                } catch {
                    let e = error as? FileFailure ?? FileFailure(FileStatus.io, "\(error)")
                    send(.cancel(id: f.id, reason: e.status, detail: e.detail), false)
                    onEvent(.failed("Paste on \(peer.name) stopped: " + (e.status == FileStatus.sourceChanged ? "“\(e.detail)” changed since it was copied" : e.detail)))
                    end(f)
                    sent = true
                }
            }
        }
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
            FileTransferEngine.Progress(incoming: false, files: f.files.count - f.first, done: f.acked, total: f.total)
        }
        lock.lock(); progressSnapshot = p; lock.unlock()
    }
}
