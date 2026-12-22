import AppKit
import Foundation
import GlideCore

/// Bidirectional clipboard sync for one authenticated session (PROTOCOL.md §5).
///
/// Local -> viewer: polls `NSPasteboard.general.changeCount` at 4 Hz on the main thread and sends
/// text (preferred) or an image as PNG. Viewer -> local: writes text and/or PNG (+ TIFF for older
/// apps). `ClipboardEchoGuard` keeps our own writes from being sent back. Pasteboard reads/writes
/// and guard state are main-thread only; image conversion runs on a utility queue.
/// The reading/writing rules live in GlideCore (`ClipboardPasteboard`, selftested).
final class ClipboardSync: @unchecked Sendable {
    private let sessionId: Int
    private let sendMessage: (ClipboardData) -> Void
    private let work = DispatchQueue(label: "glide.clipboard", qos: .utility)
    /// Also send pasteboard content marked org.nspasteboard.ConcealedType (host.json
    /// `clipboard.syncConcealed`, default false).
    let privacyNegotiated: Bool
    private let syncConcealed: Bool
    /// Managed session permissions (ENTERPRISE.md §6.3): Mac -> viewer and viewer -> Mac.
    private let allowSend: Bool
    private let allowReceive: Bool
    /// Called after each transfer (managed sessions: the audit event; never the contents).
    var onTransfer: ((_ toHost: Bool, _ image: Bool, _ bytes: Int) -> Void)?
    /// Set before `start` if the viewer can paste files copied here (§6.7): called on the main
    /// thread with the files, and with nil once something else replaced them.
    var onFiles: ((_ copied: [URL]?) -> Void)?

    // Main-thread state.
    private var echo = ClipboardEchoGuard()
    private var timer: Timer?
    private var seq: UInt32 = 0
    /// changeCount at which the pasteboard was last read as empty. Another app's copy clears the
    /// pasteboard and then writes it without a new changeCount, so a single empty read may be a
    /// copy in progress: it counts as a clear only if the next poll still finds it empty.
    private var emptyMarker: Int?
    private var stopped = false
    /// The viewer was told about copied files that are still on the pasteboard.
    private var filesAnnounced = false

    init(sessionId: Int, privacyNegotiated: Bool, syncConcealed: Bool = false, allowSend: Bool = true, allowReceive: Bool = true, send: @escaping (ClipboardData) -> Void) {
        self.sessionId = sessionId
        self.privacyNegotiated = privacyNegotiated
        self.syncConcealed = syncConcealed && privacyNegotiated
        self.allowSend = allowSend
        self.allowReceive = allowReceive
        self.sendMessage = send
    }

    private func log(_ s: String) { glideLog("session \(sessionId): clipboard: \(s)") }

    /// Begin watching. The pasteboard's current content is not sent, only later changes.
    func start() {
        DispatchQueue.main.async { [self] in
            guard !stopped, timer == nil else { return }
            guard allowSend else {
                log("sync: viewer -> Mac only (this session doesn't allow sending the Mac's clipboard)")
                return
            }
            echo.baseline(marker: NSPasteboard.general.changeCount)
            let t = Timer(timeInterval: 0.25, repeats: true) { [weak self] _ in self?.poll() }
            t.tolerance = 0.05
            RunLoop.main.add(t, forMode: .common)
            timer = t
            log("sync on" + (syncConcealed ? " (syncing concealed items too)" : "") + Self.accessNote())
        }
    }

    /// macOS 15.4+ pasteboard privacy: reading the general pasteboard from a background process
    /// can raise an "allow paste" alert or be denied (System Settings > Privacy & Security).
    /// Writing is never restricted, so only Mac -> viewer is affected.
    private static func accessNote() -> String {
        guard #available(macOS 15.4, *) else { return "" }
        switch NSPasteboard.general.accessBehavior {
        case .alwaysDeny: return " — WARNING: pasteboard access is set to Deny for this app; Mac -> viewer copies will not sync (allow it in System Settings > Privacy & Security)"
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
        }
    }

    // MARK: Local -> viewer

    private func poll() {
        let pb = NSPasteboard.general
        let marker = pb.changeCount
        guard !stopped, echo.changed(marker: marker) else { return }
        let t0 = Date()
        let content = ClipboardPasteboard.read(pb, syncConcealed: syncConcealed, files: onFiles != nil)
        if Date().timeIntervalSince(t0) > 0.5 {
            log(String(format: "reading the pasteboard took %.1f s (privacy alert or huge content?)", Date().timeIntervalSince(t0)))
        }
        guard pb.changeCount == marker else { return }
        if let urls = content?.fileURLs {
            echo.forget()
            filesAnnounced = true
            log("-> viewer: \(urls.count) copied file(s) or folder(s) announced")
            onFiles?(urls)
            return
        }
        if content != .clear || emptyMarker == marker { withdrawFiles() }
        guard let content else { return }
        if case .clear = content {
            guard emptyMarker == marker else { emptyMarker = marker; echo.recheck(); return }
            guard privacyNegotiated else { return }
        }
        if case let .skipped(why) = content { return log(why) }
        guard let hash = content.hash, echo.shouldSend(hash: hash, marker: marker) else { return }
        let seq = nextSeq()
        let deliver: (Result<ClipboardData, ClipboardRefusal>) -> Void = { [weak self] result in
            guard let self, !self.stopped, pb.changeCount == marker else { return }
            switch result {
            case let .success(c):
                self.log("-> viewer: \(c.summary)")
                self.sendMessage(c)
                self.onTransfer?(false, c.png != nil && c.text == nil, c.payloadBytes)
            case let .failure(r): self.log(r.reason)
            }
        }
        if content.needsConversion {
            work.async {
                let result = content.message(seq: seq, maxBytes: ClipboardData.maxBytes)
                DispatchQueue.main.async { deliver(result) }
            }
        } else { deliver(content.message(seq: seq, maxBytes: ClipboardData.maxBytes)) }
    }

    private func withdrawFiles() {
        guard filesAnnounced else { return }
        filesAnnounced = false
        onFiles?(nil)
    }

    private func nextSeq() -> UInt32 {
        seq &+= 1
        if seq == 0 { seq = 1 }
        return seq
    }

    // MARK: Viewer -> local

    /// Apply a clipboard received from the viewer. Callable from any thread.
    func apply(_ c: ClipboardData) {
        guard allowReceive else { return log("<- viewer: dropped (this session doesn't allow the viewer's clipboard)") }
        guard c.privacy == .ordinary || privacyNegotiated else { return }
        work.async { [self] in
            switch ClipboardPasteboard.prepare(c) {
            case let .failure(r): log("\(r.reason) (seq \(c.seq))")
            case let .success((data, tiff)):
                DispatchQueue.main.async { [self] in
                    guard !stopped else { return }
                    let pb = NSPasteboard.general
                    if data.privacy == .clear && !echo.owns(marker: pb.changeCount) { return }
                    let hash = ClipboardEchoGuard.hash(data)
                    guard echo.shouldApply(hash: hash, marker: pb.changeCount) else {
                        return log("<- viewer: \(data.summary) already on the pasteboard, kept as is")
                    }
                    // Only content we wrote is ours: a failed write must not claim the pasteboard.
                    guard let marker = ClipboardPasteboard.write(data, tiff: tiff, to: pb) else {
                        return log("<- viewer: \(data.summary) not applied (can't mark it concealed)")
                    }
                    echo.didApply(hash: hash, marker: marker)
                    withdrawFiles()
                    log("<- viewer: \(data.summary)")
                    onTransfer?(true, data.png != nil && data.text == nil, data.payloadBytes)
                }
            }
        }
    }
}

/// The host's global `log` (Encoder.swift), reachable from inside a type that defines its own `log`.
private func glideLog(_ s: String) { log(s) }
