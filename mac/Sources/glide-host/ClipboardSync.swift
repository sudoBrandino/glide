import AppKit
import Foundation
import GlideCore

/// Bidirectional clipboard sync for one authenticated session (PROTOCOL.md §5).
///
/// Used at both ends: by the host for a viewer (`Session`) and by the viewer for the computer it
/// controls (`ViewerSession`); `Peer` says which.
///
/// Local -> peer: polls the pasteboard's `changeCount` at 4 Hz on the main thread and sends
/// text (preferred) or an image as PNG. Peer -> local: writes text and/or PNG (+ TIFF for older
/// apps). `ClipboardEchoGuard` keeps our own writes from being sent back. Pasteboard reads/writes
/// and guard state are main-thread only; image conversion runs on a utility queue.
/// The reading/writing rules live in GlideCore (`ClipboardPasteboard`, selftested).
final class ClipboardSync: @unchecked Sendable {
    /// The other end of the session.
    enum Peer {
        /// This Mac is controlled, in host session `id`.
        case viewer(id: Int)
        /// This Mac controls another computer, which takes these formats up to this size
        /// (its `ClipboardCaps`).
        case host(formats: UInt32, maxBytes: Int)
    }

    private let peer: Peer
    /// What the peer takes.
    private let formats: UInt32
    private let maxBytes: Int
    private let pasteboard: NSPasteboard
    private let sendMessage: (ClipboardData) -> Void
    private let work = DispatchQueue(label: "glide.clipboard", qos: .utility)
    /// Also send pasteboard content marked org.nspasteboard.ConcealedType (host.json
    /// `clipboard.syncConcealed`, viewer.json `clipboardSecrets`; default false).
    let privacyNegotiated: Bool
    private let syncConcealed: Bool
    /// Managed session permissions (ENTERPRISE.md §6.3): this Mac -> peer and peer -> this Mac.
    private let allowSend: Bool
    private let allowReceive: Bool
    /// Called after each transfer (managed sessions: the audit event; never the contents).
    /// `toHost`: to the computer being controlled, whichever end this is.
    var onTransfer: ((_ toHost: Bool, _ image: Bool, _ bytes: Int) -> Void)?
    /// Set before `start` if the peer may be able to paste files copied here (§6.7, §6.8): called on
    /// the main thread with the files, and with nil once something else replaced them.
    var onFiles: ((_ copied: [URL]?) -> Void)?
    /// Whether the peer can paste them. Until then they are treated like any content that can't go.
    var takesFiles: () -> Bool = { true }
    /// Whether it may be told about them right now (`CopiedFilesGate`).
    var mayAnnounceFiles: () -> Bool = { true }

    // Main-thread state.
    private var echo = ClipboardEchoGuard()
    private var timer: Timer?
    private var seq: UInt32 = 0
    /// changeCount at which the pasteboard was last read as empty. Another app's copy clears the
    /// pasteboard and then writes it without a new changeCount, so a single empty read may be a
    /// copy in progress: it counts as a clear only if the next poll still finds it empty.
    private var emptyMarker: Int?
    private var stopped = false
    private var copiedFiles = CopiedFilesGate()

    init(peer: Peer, privacyNegotiated: Bool, syncConcealed: Bool = false, allowSend: Bool = true, allowReceive: Bool = true,
         pasteboard: NSPasteboard = .general, send: @escaping (ClipboardData) -> Void) {
        self.peer = peer
        switch peer {
        case .viewer: (formats, maxBytes) = (ClipboardData.capsText | ClipboardData.capsPNG, ClipboardData.maxBytes)
        case let .host(f, m): (formats, maxBytes) = (f, m)
        }
        self.pasteboard = pasteboard
        self.privacyNegotiated = privacyNegotiated
        self.syncConcealed = syncConcealed && privacyNegotiated
        self.allowSend = allowSend
        self.allowReceive = allowReceive
        self.sendMessage = send
    }

    private var peerName: String { if case .viewer = peer { return "viewer" } else { return "host" } }

    private func log(_ s: String) {
        switch peer {
        case let .viewer(id): glideLog("session \(id): clipboard: \(s)")
        case .host: viewerLog("clipboard: \(s)")
        }
    }

    private func transferred(_ c: ClipboardData, sent: Bool) {
        let toHost: Bool
        if case .viewer = peer { toHost = !sent } else { toHost = sent }
        onTransfer?(toHost, c.png != nil && c.text == nil, c.payloadBytes)
    }

    /// Begin watching. The pasteboard's current content is not sent, only later changes.
    func start() {
        DispatchQueue.main.async { [self] in
            guard !stopped, timer == nil else { return }
            guard allowSend else {
                log("sync: \(peerName) -> this Mac only (this session doesn't allow sending this Mac's clipboard)")
                return
            }
            echo.baseline(marker: pasteboard.changeCount)
            let t = Timer(timeInterval: 0.25, repeats: true) { [weak self] _ in self?.poll() }
            t.tolerance = 0.05
            RunLoop.main.add(t, forMode: .common)
            timer = t
            log("sync on" + (syncConcealed ? " (syncing concealed items too)" : "") + accessNote())
        }
    }

    /// macOS 15.4+ pasteboard privacy: reading the general pasteboard from a background process
    /// can raise an "allow paste" alert or be denied (System Settings > Privacy & Security).
    /// Writing is never restricted, so only what is copied on this Mac is affected.
    private func accessNote() -> String {
        guard #available(macOS 15.4, *) else { return "" }
        switch pasteboard.accessBehavior {
        case .alwaysDeny: return " — WARNING: pasteboard access is set to Deny for this app; what is copied on this Mac will not sync (allow it in System Settings > Privacy & Security)"
        case .ask: return " (pasteboard access: ask — macOS may show an allow-paste alert on the Mac's screen)"
        case .alwaysAllow: return " (pasteboard access: always allow)"
        default: return " (pasteboard access: default — the first Mac copy may trigger an allow-paste alert on the Mac's screen)"
        }
    }

    func stop() {
        DispatchQueue.main.async { [self] in
            stopped = true
            timer?.invalidate()
            timer = nil
            // Sync was turned off: the computer controlled from here no longer has them to paste.
            if case .host = peer { step(copiedFiles.replaced()) }
        }
    }

    // MARK: Local -> peer

    /// Look at the pasteboard now rather than at the next poll. Main thread.
    func look() { if timer != nil { poll() } }

    private func step(_ s: CopiedFilesGate.Step) {
        switch s {
        case .none: break
        case let .announce(urls):
            echo.forget()  // the peer's clipboard has them now
            log("-> \(peerName): \(urls.count) copied file(s) or folder(s) announced")
            onFiles?(urls)
        case .withdraw: onFiles?(nil)
        }
    }

    private func poll() {
        let pb = pasteboard
        let marker = pb.changeCount
        guard !stopped else { return }
        step(copiedFiles.look(marker: marker, keyboard: mayAnnounceFiles()))
        guard echo.changed(marker: marker) else { return }
        let t0 = Date()
        let content = ClipboardPasteboard.read(pb, syncConcealed: syncConcealed, files: onFiles != nil && takesFiles())
        if Date().timeIntervalSince(t0) > 0.5 {
            log(String(format: "reading the pasteboard took %.1f s (privacy alert or huge content?)", Date().timeIntervalSince(t0)))
        }
        guard pb.changeCount == marker else { return }
        if let urls = content?.fileURLs {
            return step(copiedFiles.copied(urls, marker: marker, keyboard: mayAnnounceFiles()))
        }
        // One empty read may be a copy in progress (`emptyMarker`).
        if content != .clear || emptyMarker == marker { step(copiedFiles.replaced()) }
        guard let content else { return }
        if case .clear = content {
            guard emptyMarker == marker else { emptyMarker = marker; echo.recheck(); return }
            guard privacyNegotiated else { return }
        }
        if case let .skipped(why) = content { return log(why) }
        guard content.isTaken(formats: formats) else { return log("the other computer doesn't take this kind of content, not sent") }
        guard let hash = content.hash, echo.shouldSend(hash: hash, marker: marker) else { return }
        let seq = nextSeq()
        let deliver: (Result<ClipboardData, ClipboardRefusal>) -> Void = { [weak self] result in
            guard let self, !self.stopped, pb.changeCount == marker else { return }
            switch result {
            case let .success(c):
                self.log("-> \(self.peerName): \(c.summary)")
                self.sendMessage(c)
                self.transferred(c, sent: true)
            case let .failure(r): self.log(r.reason)
            }
        }
        if content.needsConversion {
            work.async { [maxBytes] in
                let result = content.message(seq: seq, maxBytes: maxBytes)
                DispatchQueue.main.async { deliver(result) }
            }
        } else { deliver(content.message(seq: seq, maxBytes: maxBytes)) }
    }

    private func nextSeq() -> UInt32 {
        seq &+= 1
        if seq == 0 { seq = 1 }
        return seq
    }

    // MARK: Peer -> local

    /// Apply a clipboard received from the peer. Callable from any thread.
    func apply(_ c: ClipboardData) {
        guard allowReceive else { return log("<- \(peerName): dropped (this session doesn't allow the \(peerName)'s clipboard)") }
        guard c.privacy == .ordinary || privacyNegotiated else { return }
        work.async { [self] in
            switch ClipboardPasteboard.prepare(c) {
            case let .failure(r): log("\(r.reason) (seq \(c.seq))")
            case let .success((data, tiff)):
                DispatchQueue.main.async { [self] in
                    guard !stopped else { return }
                    let pb = pasteboard
                    if data.privacy == .clear && !echo.owns(marker: pb.changeCount) { return }
                    let hash = ClipboardEchoGuard.hash(data)
                    guard echo.shouldApply(hash: hash, marker: pb.changeCount) else {
                        return log("<- \(peerName): \(data.summary) already on the pasteboard, kept as is")
                    }
                    // Only content we wrote is ours: a failed write must not claim the pasteboard.
                    guard let marker = ClipboardPasteboard.write(data, tiff: tiff, to: pb) else {
                        return log("<- \(peerName): \(data.summary) not applied (can't mark it concealed)")
                    }
                    echo.didApply(hash: hash, marker: marker)
                    step(copiedFiles.replaced())
                    log("<- \(peerName): \(data.summary)")
                    transferred(data, sent: false)
                }
            }
        }
    }
}

/// The host's global `log` (Encoder.swift), reachable from inside a type that defines its own `log`.
private func glideLog(_ s: String) { log(s) }
