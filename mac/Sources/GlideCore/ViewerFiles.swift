import Foundation

/// File transfer with the computer this Mac controls (PROTOCOL.md §6), for one connection: files
/// sent to it, files it sends, asked for or not, and files copied here that are pasted there (§6.8).
/// Every method can be called from any thread;
/// `onNotice` and `onAudit` run on the transfer queue.
public final class ViewerFiles: @unchecked Sendable {
    /// What the session's controls show.
    public struct State: Equatable, Sendable {
        /// The other computer takes files, and this session may send them.
        public var sends: Bool
        /// It can send the files copied there.
        public var gets: Bool
        public var busy = false
        /// "Sending 3 files, 45%" while something is on its way.
        public var progress: String?
        public init(sends: Bool, gets: Bool, busy: Bool = false, progress: String? = nil) {
            self.sends = sends; self.gets = gets; self.busy = busy; self.progress = progress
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
    private let lock = NSLock()
    /// The other computer's `FileCaps`.
    private var caps: UInt32?
    /// Files copied here. nil while the other computer can't paste them.
    private var copied: FileClipHost?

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
        let e = FileTransferEngine(config: .init(downloadDir: o.downloadDir, limits: o.limits, receive: mayGet, hostRole: false, peer: o.peer, kept: o.kept))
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
        let p = engine.progress + (copied?.progress ?? [])
        // What is on its way shows, with Cancel, whatever the other computer says about itself.
        guard sends || gets || !p.isEmpty || engine.waits else { return nil }
        return State(sends: sends, gets: gets, busy: !p.isEmpty || engine.waits, progress: Self.text(p))
    }

    /// Whom this connection turned out to be with: what an earlier one to it left goes on (§6.9).
    public func identify(_ peer: FilePeer) { who = peer; engine.identify(peer) }
    /// The computer at the other end, and in a managed session the user there. Main thread.
    public private(set) var who: FilePeer?

    static func text(_ p: [FileTransferEngine.Progress]) -> String? {
        guard !p.isEmpty else { return nil }
        return p.map {
            let percent = $0.total == 0 ? 100 : Int((Double($0.done) / Double($0.total) * 100).rounded(.down))
            return "\($0.incoming ? "Receiving" : "Sending") \(FileOffers.fileText($0.files)), \(min(percent, 100))%"
        }.joined(separator: " · ")
    }

    /// `held`: where they are, if only for this.
    public func send(_ urls: [URL], held: DropFolder? = nil) {
        guard state?.sends == true else { return onNotice(.failed("\(engine.peerCapitalized) doesn't accept files")) }
        engine.sendItems(urls, held: held)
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
    public func revokeCopied() { pasting?.revoke() }

    public func cancelAll() {
        engine.cancelAll()
        pasting?.cancelAll()
    }

    /// The connection is over. What was sent and received until now is still reported. `lost`: transfers go
    /// on when it is back, if the other computer can. Else they end, also those that waited already.
    public func stop(lost: Bool = false) {
        engine.stop(lost: lost) { withExtendedLifetime(self) {} }
        pasting?.stop { withExtendedLifetime(self) {} }
    }

    public func handle(_ m: FileMessage) {
        if FileClipHost.wants(m, from: .host) {
            guard let c = pasting else { return }
            if case .clipList = m { return beforeListing { c.handle(m) } }
            return c.handle(m)
        }
        switch m {
        case let .caps(flags, maxTotalBytes, maxFiles):
            let needs = FileMessage.capsPaste | FileMessage.capsReceive
            let gone: FileClipHost? = lock.withLock {
                caps = flags
                let before = copied
                guard mayAnnounce, flags & needs == needs else { copied = nil; return before }
                if before == nil {
                    let c = makeCopied(FileLimits(maxTotalBytes: maxTotalBytes, maxFiles: Int(maxFiles)))
                    c.onEvent = { [weak self] in self?.on($0) }
                    c.isLocked = { [weak self] in self?.isLocked() ?? true }
                    copied = c
                }
                return nil
            }
            gone?.revoke()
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
        case let .failed(why): onNotice(.failed(why))
        case let .info(m): onNotice(.info(m))
        case .paused: onNotice(.paused)
        case let .goesOn(incoming, files, bytes): onNotice(.goesOn(incoming: incoming, files: files, bytes: bytes))
        }
    }
}
