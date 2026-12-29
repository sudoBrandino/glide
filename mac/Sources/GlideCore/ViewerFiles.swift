import Foundation

/// File transfer with the computer this Mac controls (PROTOCOL.md §6), for one connection: files
/// sent to it, files it sends, asked for or not, files copied here that are pasted there (§6.8), and
/// files copied there that are pasted here (§6.7).
/// Every method can be called from any thread;
/// `onNotice` and `onAudit` run on the transfer queue.
public final class ViewerFiles: @unchecked Sendable {
    /// What the session's controls show.
    public struct State: Equatable, Sendable {
        /// The other computer takes files, and this session may send them.
        public var sends: Bool
        /// It can send the files copied there.
        public var gets: Bool
        /// It shows its folders (§15).
        public var shows = false
        /// What is picked in those folders may come here. A connection for files only never has `gets`.
        public var downloads = false
        public var busy = false
        /// "Sending 3 files, 45%" with speed and time left once enough bytes have arrived.
        public var progress: String?
        public init(sends: Bool, gets: Bool, shows: Bool = false, downloads: Bool = false, busy: Bool = false, progress: String? = nil) {
            self.sends = sends; self.gets = gets; self.shows = shows; self.downloads = downloads; self.busy = busy; self.progress = progress
        }
    }

    public enum Notice: Equatable, Sendable {
        case started(incoming: Bool, files: Int, bytes: UInt64)
        /// Complete and checked. `items`: the top-level files and folders.
        case received(files: Int, bytes: UInt64, items: [URL])
        /// The other computer has saved them, or a program there has read them to paste.
        case sent(files: Int, bytes: UInt64)
        case failed(String)
        case info(String)
        /// The connection is gone; the transfers go on once it is back (§6.9).
        case paused
        case goesOn(incoming: Bool, files: Int, bytes: UInt64)

        /// Counts and sizes only: the texts of `failed` and `info` can name a file.
        public var logText: String {
            func what(_ files: Int, _ bytes: UInt64) -> String { "\(FileOffers.fileText(files)) (\(FileOffers.byteText(bytes)))" }
            switch self {
            case let .started(incoming, files, bytes): return "\(incoming ? "receiving" : "sending") \(what(files, bytes))"
            case let .received(files, bytes, _): return "received \(what(files, bytes))"
            case let .sent(files, bytes): return "sent \(what(files, bytes))"
            case .failed: return "a transfer failed (the session window said why)"
            case .info: return "a note about a transfer (shown in the session window)"
            case .paused: return "the connection is gone, transfers wait for it to come back"
            case let .goesOn(incoming, files, bytes): return "a transfer goes on: \(incoming ? "receiving" : "sending") \(what(files, bytes))"
            }
        }
    }

    public struct Options {
        public var downloadDir: URL
        public var limits: FileLimits
        /// The other computer's name.
        public var peer: String
        /// nil = not a managed session.
        public var permissions: CloudPermissions?
        /// What earlier connections of this window left.
        public var kept: KeptTransfers
        /// See `FileTransferEngine.Config.onlyWanted`.
        public var onlyWanted = false
        /// Files copied there, for programs here. Outlives the connection, as `kept`.
        public var paste: FilePaste?
        /// Files copied here that programs there may still be pasting. Outlives the connection, as `kept`. nil: nothing of
        /// that goes on.
        public var keptClips: KeptClips?
        public init(downloadDir: URL, limits: FileLimits = FileLimits(), peer: String, permissions: CloudPermissions? = nil, kept: KeptTransfers = KeptTransfers()) {
            self.downloadDir = downloadDir; self.limits = limits; self.peer = peer; self.permissions = permissions; self.kept = kept
        }
    }

    public var onNotice: (Notice) -> Void = { _ in }
    /// Everything sent and received, however it ended.
    public var onAudit: ((_ sent: Bool, FileTransferred) -> Void)?
    /// For the log. Names no files.
    public var onLog: (String) -> Void = { _ in }
    /// Runs its argument once `announce` and `withdraw` were called for what is on the clipboard at
    /// this moment: the other computer is about to get a list of copied files, and only of those.
    public var beforeListing: (@escaping () -> Void) -> Void = { $0() }
    /// This Mac is locked now: a program on the other computer can't start to paste files copied here
    /// (§6.8). Set it before the first message; asked on the queue of the copied files.
    public var isLocked: () -> Bool = { false }

    public let downloadDir: URL
    let engine: FileTransferEngine
    private let maySend: Bool, mayGet: Bool, mayAnnounce: Bool
    private let makeCopied: (FileLimits) -> FileClipHost
    private let paste: FilePaste?
    private let keptClips: KeptClips?
    private let lock = NSLock()
    /// The other computer's `FileCaps`.
    private var caps: UInt32?
    /// Files copied here. nil while the other computer can't paste them.
    private var copied: FileClipHost?
    private var whoValue: FilePeer?
    /// The clips whose list was asked for, until `beforeListing` has looked.
    private var looking: Set<UInt32> = []

    /// `send(message, onSent)`: `onSent` (chunks) runs once the bytes left the send queue.
    /// `canSendBulk`: whether another chunk would hold up nothing else. Called on the transfer queue.
    public init(_ o: Options, send: @escaping (FileMessage, (() -> Void)?) -> Void, canSendBulk: @escaping () -> Bool) {
        downloadDir = o.downloadDir
        maySend = o.permissions.map(ManagedPermissions.hostAcceptsFiles) ?? true
        mayGet = o.permissions.map(ManagedPermissions.hostSendsFiles) ?? true
        mayAnnounce = o.permissions.map(ManagedPermissions.viewerSendsCopiedFiles) ?? true
        let filtered: (FileMessage, (() -> Void)?) -> Void = { m, onSent in
            if let p = o.permissions, !ManagedPermissions.viewerMaySend(.file(m), p) { onSent?(); return }
            send(m, onSent)
        }
        paste = o.permissions.map(ManagedPermissions.hostSendsCopiedFiles) ?? true ? o.paste : nil
        // What this session doesn't allow doesn't wait for another one either.
        if paste == nil { o.paste?.disconnected() }
        paste?.connected { filtered($0, nil) }
        keptClips = o.keptClips
        if !mayAnnounce { o.keptClips?.forget() }
        makeCopied = { theirs in
            let c = FileClipHost(limits: o.limits.min(theirs), peer: .host)
            c.canSendBulk = canSendBulk
            c.send = { [weak c] m, bulk in
                if case let .clipListing(clip, _, _, _, _) = m {
                    filtered(m) { c?.listingSent(clip) }
                } else {
                    filtered(m, bulk ? { c?.kick() } : nil)
                }
            }
            return c
        }
        var config = FileTransferEngine.Config(downloadDir: o.downloadDir, limits: o.limits, receive: mayGet, hostRole: false, peer: o.peer, kept: o.kept)
        config.onlyWanted = o.onlyWanted
        let e = FileTransferEngine(config: config)
        engine = e
        e.canSendBulk = canSendBulk
        e.send = { [weak e] m, bulk in filtered(m, bulk ? { e?.kick() } : nil) }
        e.onEvent = { [weak self] in self?.on($0) }
    }

    /// nil until the other computer said what it can do, or when that is nothing.
    public var state: State? {
        let (caps, copied) = lock.withLock { (self.caps, self.copied) }
        guard let c = caps else { return nil }
        let sends = maySend && c & FileMessage.capsReceive != 0, gets = mayGet && c & FileMessage.capsSend != 0
        let p = engine.progress + (copied?.progress ?? []) + (paste?.progress ?? [])
        // What is on its way shows, with Cancel, whatever the other computer says about itself.
        let shows = c & FileMessage.capsFolders != 0
        guard sends || gets || shows || !p.isEmpty || engine.waits else { return nil }
        return State(sends: sends, gets: gets, shows: shows, downloads: shows && mayGet, busy: !p.isEmpty || engine.waits, progress: Self.text(p))
    }

    /// Files are on their way, about to be, or wait to go on.
    public var moves: Bool { engine.busy || state?.busy == true }

    /// Whom this connection turned out to be with: what an earlier one to it left goes on (§6.9).
    public func identify(_ peer: FilePeer) {
        // The copied files may be there already, or come later.
        let c: FileClipHost? = lock.withLock {
            defer { whoValue = peer }
            return whoValue == nil ? copied : nil
        }
        keptClips?.forget(allBut: peer)
        if let c { goOn(c, peer) }
        engine.identify(peer)
        paste?.identify(peer)
    }
    /// The computer at the other end, and in a managed session the user there.
    public var who: FilePeer? { lock.withLock { whoValue } }
    private func goOn(_ c: FileClipHost, _ who: FilePeer) { if let keptClips { c.goOn(from: keptClips, as: who) } }

    static func text(_ p: [FileTransferEngine.Progress], at now: TimeInterval = KeptTransfers.now()) -> String? {
        guard !p.isEmpty else { return nil }
        return p.map { transfer in
            let percent = transfer.done >= transfer.total ? 100 : Int(Double(transfer.done) / Double(transfer.total) * 100)
            let progress = "\(transfer.incoming ? "Receiving" : "Sending") \(FileOffers.fileText(transfer.files)), \(percent)%"
            // Check freshness here too: a stalled transfer may publish no more snapshots.
            guard percent < 100, let estimate = transfer.estimate, now < estimate.expires else { return progress }
            let seconds = Double(transfer.total - transfer.done) / estimate.bytesPerSecond
            return "\(progress) · \(speed(estimate.bytesPerSecond)) · \(timeLeft(seconds))"
        }.joined(separator: " · ")
    }

    private static func speed(_ bytes: Double) -> String {
        // Change units before rounding up to 1000.
        if bytes < 1 { return "<1 B/s" }
        if bytes < 999.5 { return "\(Int(bytes.rounded())) B/s" }
        if bytes < 999_950 { return String(format: "%.1f KB/s", bytes / 1_000) }
        if bytes < 999_950_000 { return String(format: "%.1f MB/s", bytes / 1_000_000) }
        return String(format: "%.1f GB/s", bytes / 1_000_000_000)
    }

    private static func timeLeft(_ seconds: Double) -> String {
        if seconds.rounded() < 60 { return "about \(max(1, Int(seconds.rounded()))) sec left" }
        let minutes = (seconds / 60).rounded()
        if minutes < 60 { return "about \(Int(minutes)) min left" }
        let hours = (seconds / 3600).rounded()
        return hours > 99 ? "over 99 hr left" : "about \(Int(hours)) hr left"
    }

    /// The file window is about to ask for something that goes into `dir`: see `FileTransferEngine.want`.
    public func want(_ request: UInt32, into dir: URL, only: FileTransferEngine.Asked, done: (([URL]?) -> Void)? = nil) {
        engine.want(request, into: dir, only: only, done: done)
    }

    /// Every message about folders, on the queue that `handle` is called on: the offer that follows the answer to a
    /// `get` finds its folder then, however long the main thread takes to show anything.
    public func heard(_ m: FolderMessage) {
        if case let .result(request, status, _, id) = m, request != 0 { engine.answered(request, id: status == FileStatus.ok ? id : 0) }
    }

    /// `held`: where they are, if only for this. `into`: tells the other computer the folder they go into there
    /// (`FileBrowser.putting`).
    public func send(_ urls: [URL], held: DropFolder? = nil, into: ((UInt32) -> Void)? = nil) {
        guard state?.sends == true else { return onNotice(.failed("\(engine.peerCapitalized) doesn't accept files")) }
        engine.sendItems(urls, held: held, into: into)
    }

    /// Asks for the files copied on the other computer.
    public func get() {
        guard state?.gets == true else { return onNotice(.failed("\(engine.peerCapitalized) doesn't send files")) }
        engine.queue.async { [self] in engine.send(.pull, false) }
    }

    /// Whether the other computer can paste files copied here.
    public var takesCopied: Bool { pasting != nil }
    private var pasting: FileClipHost? { lock.withLock { copied } }

    /// These files were copied here. Nothing is sent but how many there are, until something there
    /// pastes them.
    public func announce(_ urls: [URL]) { pasting?.announce(urls) }

    /// They are no longer on this Mac's clipboard. A running paste goes on.
    public func withdraw() { pasting?.withdraw() }

    /// Clipboard sync was turned off: nothing copied until now can be pasted any more.
    public func revokeCopied() {
        let c = pasting
        c?.revoke()
        keptClips?.forget(before: c)
    }

    public func cancelAll() {
        engine.cancelAll()
        let c = pasting
        c?.cancelAll()
        keptClips?.forget(before: c)
        paste?.cancelAll()
    }

    /// The connection is over. What was sent and received until now is still reported. `lost`: transfers go
    /// on when it is back, if the other computer can. Else they end, also those that waited already. `done`: no half
    /// file is left then, unless it waits for the connection, and everything was reported.
    public func stop(lost: Bool = false, _ done: (() -> Void)? = nil) {
        let told = DispatchGroup()
        told.enter()
        engine.stop(lost: lost) { told.leave() }
        if !lost { keptClips?.forget() }
        if let c = pasting {
            told.enter()
            c.stop(lost: lost) { told.leave() }
        }
        if let paste {
            if lost { paste.lost() } else { paste.disconnected() }
            told.enter()
            paste.flush { told.leave() }
        }
        told.notify(queue: engine.queue) { withExtendedLifetime(self) { done?() } }
    }

    public func handle(_ m: FileMessage) {
        if let paste, paste.wants(m) { return paste.handle(m) }
        if FileClipHost.wants(m, from: .host) {
            guard let c = pasting else { return }
            if case let .clipList(clip) = m {
                // One answer for all who ask meanwhile (§6.7). Twice as many clips as are remembered.
                guard lock.withLock({ looking.count < 2 * FileClipHost.clipsKept && looking.insert(clip).inserted }) else { return }
                return beforeListing { [self] in
                    lock.withLock { _ = looking.remove(clip) }
                    c.handle(m)
                }
            }
            return c.handle(m)
        }
        switch m {
        case let .caps(flags, maxTotalBytes, maxFiles):
            paste?.setCaps(flags)
            let needs = FileMessage.capsPaste | FileMessage.capsReceive
            let (gone, new, who): (FileClipHost?, FileClipHost?, FilePeer?) = lock.withLock {
                caps = flags
                let before = copied
                guard mayAnnounce, flags & needs == needs else { copied = nil; return (before, nil, nil) }
                if before == nil {
                    let c = makeCopied(FileLimits(maxTotalBytes: maxTotalBytes, maxFiles: Int(maxFiles)))
                    c.onEvent = { [weak self] in self?.on($0) }
                    c.isLocked = { [weak self] in self?.isLocked() ?? true }
                    copied = c
                    return (nil, c, whoValue)
                }
                return (nil, nil, nil)
            }
            gone?.revoke()
            gone?.stop()
            let c = pasting
            // A host that can't go on, or can't paste, isn't asked.
            if c == nil || flags & FileMessage.capsPasteResume == 0 { keptClips?.forget(before: c) }
            c?.setCaps(flags)
            if let new, let who { goOn(new, who) }
            engine.handle(m)
        case let .pullResult(status, detail):
            // On success an offer follows.
            if status != FileStatus.ok { engine.queue.async { [self] in onNotice(.info(engine.said(status, detail))) } }
        case .pull, .clip, .clipList, .clipListing, .clipFetch: break
        default: engine.handle(m)
        }
    }

    private func on(_ e: FileClipHost.Event) {
        switch e {
        case let .started(files, bytes): onNotice(.started(incoming: false, files: files, bytes: bytes))
        case let .sent(files, bytes, names, partial): onAudit?(true, .init(files: files, bytes: bytes, names: names, partial: partial))
        case let .pasted(files, bytes): onNotice(.sent(files: files, bytes: bytes))
        case let .failed(why): onNotice(.failed(why))
        case let .info(m): onLog(m)
        }
    }

    private func on(_ e: FileTransferEngine.Event) {
        switch e {
        case let .started(incoming, files, bytes): onNotice(.started(incoming: incoming, files: files, bytes: bytes))
        case let .received(files, bytes, _, items): onNotice(.received(files: files, bytes: bytes, items: items))
        case let .sent(files, bytes): onNotice(.sent(files: files, bytes: bytes))
        case let .transferred(incoming, t): onAudit?(!incoming, t)
        case .arrived: break  // `received` or `failed` says how it ended
        case let .failed(why): onNotice(.failed(why))
        case let .info(m): onNotice(.info(m))
        case .paused: onNotice(.paused)
        case let .goesOn(incoming, files, bytes): onNotice(.goesOn(incoming: incoming, files: files, bytes: bytes))
        }
    }
}
