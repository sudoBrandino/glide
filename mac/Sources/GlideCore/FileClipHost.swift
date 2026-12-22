import Darwin
import Foundation

/// Files copied on this Mac, for a viewer that pastes them on its PC (PROTOCOL.md §6.7). Copying
/// only announces them. The viewer asks for the list, and then for contents, when something there
/// pastes. Independent of `FileTransferEngine`: up to `maxFetches` fetches run at once.
///
/// All state lives on `queue`, except the clip counter (`lock`).
public final class FileClipHost: @unchecked Sendable {
    public enum Event: Equatable {
        /// These files' contents were sent, whatever the viewer says about them: for the audit
        /// (`names`: their top-level files and folders). `partial`: only a part of this one file.
        case sent(files: Int, bytes: UInt64, names: [String], partial: Bool)
        /// The viewer says a program there read this many files to the end: for the user.
        case pasted(files: Int, bytes: UInt64)
        case failed(String)
        case info(String)
    }

    /// Fetches open at once, and copies remembered so that a running paste goes on (§6.7).
    public static let maxFetches = 4
    public static let clipsKept = 4

    private struct Clip {
        let id: UInt32
        let urls: [URL]
        /// Fixed when it is first asked for: every answer and every fetch sees the same files.
        var files: FileCollection?
    }

    private final class Fetch {
        let id: UInt32
        let out: FileOutgoing
        let files: [FileSource]
        let first: Int
        var acked: UInt64 = 0
        /// Every file was sent; only the viewer's FileDone or FileCancel is left.
        var allSent = false
        /// `.sent` was reported.
        var recorded = false
        init(id: UInt32, files c: FileCollection, first: Int) {
            self.id = id
            self.first = first
            files = c.files
            out = FileOutgoing(id: id, c, first: first, strict: true)
        }
    }

    public let queue = DispatchQueue(label: "glide.fileclip", qos: .utility)
    public let limits: FileLimits
    /// Sends a message to the viewer; `bulk` = a file chunk (low priority).
    /// Must call `listingSent` once a `clipListing` left the connection's send queue.
    public var send: (FileMessage, _ bulk: Bool) -> Void = { _, _ in }
    /// May a chunk be sent right now (no video backlog)? Polled.
    public var canSendBulk: () -> Bool = { true }
    public var onEvent: (Event) -> Void = { _ in }

    private var clips: [Clip] = []
    private var fetches: [Fetch] = []
    /// Clips whose list is on its way out. Asking again gets no second copy: lists are long, and a
    /// viewer that reads slowly could make them pile up here.
    private var listing: Set<UInt32> = []
    private var pumpScheduled = false
    private var stopped = false
    private let lock = NSLock()
    private var lastClip: UInt32 = 0
    private var progressSnapshot: [FileTransferEngine.Progress] = []

    public init(limits: FileLimits) { self.limits = limits }

    /// Is `m` for this class rather than for the transfer engine?
    public static func wants(_ m: FileMessage) -> Bool {
        switch m {
        case .clipList, .clipFetch: return true
        case let .ack(id, _), let .done(id, _), let .cancel(id, _, _): return FileMessage.isFetchId(id)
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
            if clips.count > Self.clipsKept { clips.removeFirst() }
        }
        send(.clip(clip: id, items: UInt32(clamping: urls.count)), false)
    }

    /// Something else is on the clipboard now. Running pastes go on.
    public func withdraw() { send(.clip(clip: nextClip(), items: 0), false) }

    public func handle(_ m: FileMessage) { queue.async { [self] in if !stopped { handleOnQueue(m) } } }

    /// Re-check the bulk gate now (a chunk left the connection's send queue).
    public func kick() { queue.async { [self] in pump() } }

    /// The list of `clip` left the connection's send queue.
    public func listingSent(_ clip: UInt32) { queue.async { [self] in listing.remove(clip) } }

    /// Cancel every fetch (the menu's Cancel File Transfer).
    public func cancelAll() {
        queue.async { [self] in
            for f in fetches {
                send(.cancel(id: f.id, reason: FileStatus.cancelled, detail: "cancelled on the Mac"), false)
                end(f)
            }
        }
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
        case let .clipFetch(id, clip, first): fetch(id, clip: clip, first: Int(first))
        case let .ack(id, n):
            guard let f = fetches.first(where: { $0.id == id }) else { return }
            f.acked = max(f.acked, min(n, f.out.sent))
            publishProgress()
            pump()
        case let .done(id, n):
            if let f = fetches.first(where: { $0.id == id }) { end(f, pasted: Int(n)) }
        case let .cancel(id, reason, _):
            guard let f = fetches.first(where: { $0.id == id }) else { return }
            onEvent(.info("the viewer stopped a paste (\(FileStatus.text(reason)))"))
            end(f)
        default: break
        }
    }

    private func list(_ id: UInt32) {
        guard listing.insert(id).inserted else { return }
        func refuse(_ status: UInt8, _ why: String) {
            send(.clipListing(clip: id, status: status, detail: why, totalBytes: 0, files: []), false)
            onEvent(.failed("Copied files not pasted: \(why)"))
        }
        guard let i = clips.firstIndex(where: { $0.id == id }) else { return refuse(FileStatus.nothing, "those files are no longer on the Mac clipboard") }
        let files: FileCollection
        if let known = clips[i].files { files = known } else {
            for u in clips[i].urls {
                var st = stat()
                guard lstat(u.path, &st) == 0 else { return refuse(FileStatus.nothing, "“\(u.lastPathComponent)” is no longer where it was copied") }
            }
            switch FileCollector.collect(clips[i].urls, limits: limits) {
            case let .failure(f): return refuse(f.status, f.detail)
            case let .success(c): files = c
            }
            clips[i].files = files
        }
        var note = ""
        if !files.skipped.isEmpty {
            note = "Left out: " + files.skipped.prefix(3).joined(separator: ", ") + (files.skipped.count > 3 ? " and \(files.skipped.count - 3) more" : "")
        }
        guard !files.files.isEmpty else { return refuse(FileStatus.nothing, note.isEmpty ? "only empty folders were copied" : note) }
        send(.clipListing(clip: id, status: FileStatus.ok, detail: note, totalBytes: files.total, files: files.files.map(\.entry)), false)
        onEvent(.info("the viewer asked for the copied files: \(FileOffers.fileText(files.files.count)), \(FileOffers.byteText(files.total))" + (note.isEmpty ? "" : " (\(note))")))
    }

    private func fetch(_ id: UInt32, clip: UInt32, first: Int) {
        let refuse = { (status: UInt8, why: String) in self.send(.cancel(id: id, reason: status, detail: why), false) }
        guard FileMessage.isFetchId(id), !fetches.contains(where: { $0.id == id }) else { return refuse(FileStatus.protocolError, "bad fetch id") }
        guard let files = clips.first(where: { $0.id == clip })?.files, first < files.files.count else { return refuse(FileStatus.nothing, "those files are no longer on the Mac clipboard") }
        guard fetches.count < Self.maxFetches else { return refuse(FileStatus.busy, "too many pastes at once") }
        fetches.append(Fetch(id: id, files: files, first: first))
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
                do {
                    guard let m = try f.out.next() else { f.allSent = true; record(f); continue }
                    if case .chunk = m { send(m, true) } else { send(m, false) }
                    sent = true
                } catch {
                    let e = error as? FileFailure ?? FileFailure(FileStatus.io, "\(error)")
                    send(.cancel(id: f.id, reason: e.status, detail: e.detail), false)
                    onEvent(.failed("Paste on the viewer stopped: " + (e.status == FileStatus.sourceChanged ? "“\(e.detail)” changed since it was copied" : e.detail)))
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

    /// Report what was sent, once. It goes by what left this Mac and never by what the viewer
    /// says: a modified one could take the files and not acknowledge them.
    private func record(_ f: Fetch) {
        guard !f.recorded else { return }
        f.recorded = true
        var whole = f.files[f.first..<f.out.filesSent]
        var rest = f.out.sent - Self.size(whole)  // of the next file
        if rest > 0, rest == f.files[whole.endIndex].entry.size {  // only its FileEnd is missing
            whole = f.files[f.first...whole.endIndex]
            rest = 0
        }
        if !whole.isEmpty { onEvent(.sent(files: whole.count, bytes: Self.size(whole), names: Self.names(whole), partial: false)) }
        if rest > 0 { onEvent(.sent(files: 1, bytes: rest, names: Self.names(f.files[whole.endIndex...whole.endIndex]), partial: true)) }
    }

    private static func size(_ files: ArraySlice<FileSource>) -> UInt64 { files.reduce(0) { $0 + $1.entry.size } }

    /// The top-level files and folders of `files`.
    private static func names(_ files: ArraySlice<FileSource>) -> [String] {
        files.reduce(into: []) { names, f in
            let top = String(f.entry.path.prefix { $0 != "/" })
            if names.last != top { names.append(top) }
        }
    }

    private func publishProgress() {
        let p = fetches.map { f in
            FileTransferEngine.Progress(incoming: false, files: f.files.count - f.first, done: f.acked,
                                        total: f.files[f.first...].reduce(0) { $0 + $1.entry.size })
        }
        lock.lock(); progressSnapshot = p; lock.unlock()
    }
}
