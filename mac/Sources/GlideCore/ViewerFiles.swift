import Foundation

/// File transfer with the computer this Mac controls (PROTOCOL.md §6), for one connection: files
/// sent to it, and files it sends, asked for or not. Every method can be called from any thread;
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
        /// The other computer has saved them.
        case sent(files: Int, bytes: UInt64)
        case failed(String)
        case info(String)

        /// Counts and sizes only: the texts of `failed` and `info` can name a file.
        public var logText: String {
            func what(_ files: Int, _ bytes: UInt64) -> String { "\(FileOffers.fileText(files)) (\(FileOffers.byteText(bytes)))" }
            switch self {
            case let .started(incoming, files, bytes): return "\(incoming ? "receiving" : "sending") \(what(files, bytes))"
            case let .received(files, bytes, _): return "received \(what(files, bytes))"
            case let .sent(files, bytes): return "sent \(what(files, bytes))"
            case .failed: return "a transfer failed (the session window said why)"
            case .info: return "a note about a transfer (shown in the session window)"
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
        public init(downloadDir: URL, limits: FileLimits = FileLimits(), peer: String, permissions: CloudPermissions? = nil) {
            self.downloadDir = downloadDir; self.limits = limits; self.peer = peer; self.permissions = permissions
        }
    }

    public var onNotice: (Notice) -> Void = { _ in }
    /// Everything sent and received, however it ended.
    public var onAudit: ((_ sent: Bool, FileTransferred) -> Void)?

    public let downloadDir: URL
    let engine: FileTransferEngine
    private let maySend: Bool, mayGet: Bool
    private let lock = NSLock()
    /// The other computer's `FileCaps`.
    private var caps: UInt32?

    /// `send(message, onSent)`: `onSent` (chunks) runs once the bytes left the send queue.
    /// `canSendBulk`: whether another chunk would hold up nothing else. Called on the transfer queue.
    public init(_ o: Options, send: @escaping (FileMessage, (() -> Void)?) -> Void, canSendBulk: @escaping () -> Bool) {
        downloadDir = o.downloadDir
        maySend = o.permissions.map(ManagedPermissions.hostAcceptsFiles) ?? true
        mayGet = o.permissions.map(ManagedPermissions.hostSendsFiles) ?? true
        let e = FileTransferEngine(config: .init(downloadDir: o.downloadDir, limits: o.limits, receive: mayGet, hostRole: false, peer: o.peer))
        engine = e
        e.canSendBulk = canSendBulk
        e.send = { [weak e] m, bulk in
            if let p = o.permissions, !ManagedPermissions.viewerMaySend(.file(m), p) { return }
            send(m, bulk ? { e?.kick() } : nil)
        }
        e.onEvent = { [weak self] in self?.on($0) }
    }

    /// nil until the other computer said what it can do, or when that is nothing.
    public var state: State? {
        guard let c = lock.withLock({ caps }) else { return nil }
        let sends = maySend && c & FileMessage.capsReceive != 0, gets = mayGet && c & FileMessage.capsSend != 0
        guard sends || gets else { return nil }
        let p = engine.progress
        return State(sends: sends, gets: gets, busy: !p.isEmpty, progress: Self.text(p))
    }

    static func text(_ p: [FileTransferEngine.Progress]) -> String? {
        guard !p.isEmpty else { return nil }
        return p.map {
            let percent = $0.total == 0 ? 100 : Int((Double($0.done) / Double($0.total) * 100).rounded(.down))
            return "\($0.incoming ? "Receiving" : "Sending") \(FileOffers.fileText($0.files)), \(min(percent, 100))%"
        }.joined(separator: " · ")
    }

    public func send(_ urls: [URL]) {
        guard state?.sends == true else { return onNotice(.failed("\(engine.peerCapitalized) doesn't accept files")) }
        engine.sendItems(urls)
    }

    /// Asks for the files copied on the other computer.
    public func get() {
        guard state?.gets == true else { return onNotice(.failed("\(engine.peerCapitalized) doesn't send files")) }
        engine.queue.async { [self] in engine.send(.pull, false) }
    }

    public func cancelAll() { engine.cancelAll() }

    /// The connection is over. What was sent and received until now is still reported.
    public func stop() { engine.stop { withExtendedLifetime(self) {} } }

    public func handle(_ m: FileMessage) {
        switch m {
        case let .caps(flags, _, _):
            lock.withLock { caps = flags }
            engine.handle(m)
        case let .pullResult(status, detail):
            // On success an offer follows.
            if status != FileStatus.ok { engine.queue.async { [self] in onNotice(.info(engine.said(status, detail))) } }
        case .pull, .clip, .clipList, .clipListing, .clipFetch: break
        default: engine.handle(m)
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
        }
    }
}
