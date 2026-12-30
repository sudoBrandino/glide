import AppKit
import Foundation
import GlideCore

/// Bidirectional clipboard sync for one authenticated session (PROTOCOL.md §5).
///
/// Used at both ends: by the host for a viewer (`Session`) and by the viewer for the computer it
/// controls (`ViewerSession`); `Peer` says which.
///
/// Local -> peer: polls the pasteboard's `changeCount` at 4 Hz on the main thread and sends
/// text (preferred, with its formatting for a peer that takes that) or an image as PNG. Peer -> local:
/// writes text, its formatting and/or PNG (+ TIFF for older apps). `ClipboardEchoGuard` keeps our own writes from being sent back. Pasteboard reads/writes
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
    /// What the peer takes: main thread. A viewer says so once more for formatted text (`viewerTakes`).
    private var formats: UInt32
    private let maxBytes: Int
    private let pasteboard: NSPasteboard
    private let sendMessage: (ClipboardData) -> Void
    private let work = DispatchQueue(label: "glide.clipboard", qos: .utility)
    /// Also send pasteboard content marked org.nspasteboard.ConcealedType (host.json
    /// `clipboard.syncConcealed`, viewer.json `clipboardSecrets`; default false).
    let privacyNegotiated: Bool
    /// `ClipboardSwitch` was negotiated (only for `Peer.viewer`).
    let switches: Bool
    private var syncConcealed: Bool  // main thread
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
    /// Whether this Mac is locked: then nothing that is copied on it is sent, now or later. nil: macOS
    /// doesn't say.
    var isLocked: () -> Bool? = ClipboardSync.lockAnswer
    /// The same, for any thread (`ClipboardLockWatch`).
    var isLockedMeanwhile: () -> Bool? = ClipboardSync.lockAnswer
    /// A protected screen in any session counts like the lock (docs/PROTOCOL.md §10.5): what somebody copies then can be the
    /// password for it, and is for no computer.
    static let lockAnswer: () -> Bool? = { SessionTurns.isAnyProtected ? true : ScreenLock.answer }

    /// Whether sync is on (`turn`). Every change gets a number, odd while it is on: what was read before
    /// a change never goes out after it, however soon sync is on again. `switchLock` is held while
    /// something is handed to the connection. Recursive: a send that fails may end this sync.
    private var change: UInt32
    private let switchLock = NSRecursiveLock()
    /// Last marker observed by the main-thread poller, also protected by switchLock.
    /// The host receives on the channel queue. A local change that hasn't been polled
    /// yet wins a race with a remote copy, even if the main queue was busy at receipt.
    private var polledMarker: Int?

    // Main-thread state.
    /// The change that the state below follows.
    private var follows: UInt32
    /// changeCount at which the pasteboard holds a secret of the peer's.
    private var secret: Int? { didSet { hold() } }
    /// changeCount at which the pasteboard holds files copied on the peer, which are still there.
    private var promised: (at: Int, files: PastePromise)? { didSet { hold() } }
    private func hold() { Self.holders[ObjectIdentifier(self)] = secret == nil && promised == nil ? nil : self }
    private static var holders: [ObjectIdentifier: ClipboardSync] = [:]
    /// changeCount after this class cleared the pasteboard: nothing was copied here if it is still that.
    private var cleared: Int?
    /// changeCount at which a secret was sent. nil once the peer got something else: it may hold the
    /// secret until then.
    private var sentSecret: Int?
    private var echo = ClipboardEchoGuard()
    private var timer: Timer?
    private var seq: UInt32 = 0
    /// changeCount at which the pasteboard was last read as empty. Another app's copy clears the
    /// pasteboard and then writes it without a new changeCount, so a single empty read may be a
    /// copy in progress: it counts as a clear only if the next poll still finds it empty.
    private var emptyMarker: Int?
    private var stopped = false
    private var copiedFiles = CopiedFilesGate()
    private var lockGate = ClipboardLockGate()
    /// The log says that copies stay here (until one is sent again), and that macOS didn't answer.
    private var saidLocked = false, saidNoAnswer = false

    /// `switches`: the viewer may `turn` sync on and off, and `on` says how it starts there.
    init(peer: Peer, on: Bool = true, switches: Bool = false, privacyNegotiated: Bool, syncConcealed: Bool = false, allowSend: Bool = true, allowReceive: Bool = true,
         pasteboard: NSPasteboard = .general, send: @escaping (ClipboardData) -> Void) {
        self.peer = peer
        switch peer {
        case .viewer: (formats, maxBytes) = (ClipboardData.capsText | ClipboardData.capsPNG, ClipboardData.maxBytes)
        case let .host(f, m): (formats, maxBytes) = (f, m)
        }
        self.switches = switches
        change = on ? 1 : 0
        follows = change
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
            let marker = pasteboard.changeCount
            switchLock.withLock { polledMarker = marker }
            echo.baseline(marker: marker)
            let t = Timer(timeInterval: 0.25, repeats: true) { [weak self] _ in self?.poll() }
            t.tolerance = 0.05
            RunLoop.main.add(t, forMode: .common)
            timer = t
            Self.watching.add(self)
            log((Self.isOn(follows) ? "sync on" : "sync off in the viewer, which can turn it on") + (syncConcealed ? " (syncing concealed items too)" : "") + accessNote())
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

    /// The session is over, or (in the viewer) sync was turned off. On the main thread, nothing is sent
    /// once this returns.
    func stop() {
        guard Thread.isMainThread else { return DispatchQueue.main.async { self.stop() } }
        guard !stopped else { return }
        // Sync was turned off: the computer controlled from here no longer has them to paste. And if it
        // can't be told about the switch, it doesn't know that a secret has to go.
        if case let .host(formats, _) = peer {
            if formats & ClipboardData.capsSwitch == 0 { unsent() }
            step(copiedFiles.replaced())
        }
        stopped = true
        timer?.invalidate()
        timer = nil
        Self.watching.remove(self)
        removeSecret()
        takeBack()
    }

    // MARK: On and off (PROTOCOL.md §5, `ClipboardSwitch`)

    private static func isOn(_ change: UInt32) -> Bool { change % 2 == 1 }

    /// Any thread. After an off, nothing more is sent or applied. false = it was so already.
    func turn(on: Bool) -> Bool {
        let changed = switchLock.withLock { () -> Bool in
            guard Self.isOn(change) != on else { return false }
            change &+= 1
            return true
        }
        if changed { DispatchQueue.main.async { self.follow() } }
        return changed
    }

    /// Main thread: catch up with `turn`. What was copied until now isn't sent.
    private func follow() {
        let now = switchLock.withLock { change }
        guard now != follows, !stopped else { return }
        let wasOn = Self.isOn(follows) || now &- follows > 1  // also when it is on again already
        follows = now
        let marker = pasteboard.changeCount
        if allowSend { switchLock.withLock { polledMarker = marker } }
        echo.baseline(marker: marker)
        echo.forget()
        emptyMarker = nil
        copiedFiles = CopiedFilesGate()
        if wasOn { removeSecret(); takeBack() }
        // The viewer removed it, unless it was still on its way while sync was off for a moment.
        if Self.isOn(now), let at = sentSecret, pasteboard.changeCount != at { unsent() }
        log("sync turned \(Self.isOn(now) ? "on" : "off") in the viewer")
    }

    /// Hands something to the connection, unless sync was switched since `at`.
    @discardableResult private func sending(at: UInt32, _ send: () -> Void) -> Bool {
        switchLock.withLock {
            guard change == at, Self.isOn(at) else { return false }
            send()
            return true
        }
    }

    /// Any thread: the viewer said what it takes (`ClipboardTakes`, §5.1). Text and pictures always go.
    func viewerTakes(_ f: UInt32) {
        DispatchQueue.main.async { [self] in formats = ClipboardData.capsText | ClipboardData.capsPNG | f & ClipboardData.capsFormatted }
    }

    /// Main thread: also send what is marked as a secret, from the next copy on.
    func setSyncConcealed(_ on: Bool) { syncConcealed = on && privacyNegotiated }

    // MARK: Secrets don't outlive the sync (§5)

    /// Main thread: nobody is left to clear a secret of the peer's. Only if it is still there.
    private func removeSecret() {
        guard let at = secret else { return }
        secret = nil
        guard pasteboard.changeCount == at else { return }
        clear()
        log("a secret from the \(peerName) was removed, because its sync ended")
    }

    /// Main thread: something that isn't sent took the place of what was sent. If that was a secret, the
    /// peer must not keep it.
    private func unsent() {
        guard let at = sentSecret else { return }
        let clear = ClipboardData(seq: nextSeq(), privacy: .clear)
        sentSecret = nil  // before sending: if that fails, it may end this sync
        guard sending(at: follows, { sendMessage(clear) }) else { return sentSecret = at }  // see `follow`
        echo.forget()  // the same secret copied again is a new copy
        log("-> \(peerName): the secret sent before is no longer on this Mac's clipboard, cleared")
    }

    /// Main thread, when Glide quits: the same for every session, and files that nobody could get any more.
    static func removeSecrets() { for s in Array(holders.values) { s.removeSecret(); s.takeBack() } }

    // MARK: Local -> peer

    /// Look at the pasteboard now rather than at the next poll. Main thread.
    func look() { if timer != nil { poll() } }

    /// The same in every session, as viewer and as host. Main thread.
    static func lookAll() { for s in watching.allObjects { s.look() } }
    /// Those that have started.
    private static let watching = NSHashTable<ClipboardSync>.weakObjects()

    private func step(_ s: CopiedFilesGate.Step) {
        switch s {
        case .none: break
        case let .announce(urls):
            echo.forget()  // the peer's clipboard has them now
            log("-> \(peerName): \(urls.count) copied file(s) or folder(s) announced")
            sending(at: follows) { onFiles?(urls) }
        case .withdraw: sending(at: follows) { onFiles?(nil) }
        }
    }

    private func poll() {
        guard !stopped else { return }
        follow()
        let pb = pasteboard
        let marker = pb.changeCount
        switchLock.withLock { polledMarker = marker }
        guard Self.isOn(follows) else { return echo.baseline(marker: marker) }  // not even read
        let locked = isLocked()
        if locked == nil, !saidNoAnswer {
            saidNoAnswer = true
            log("macOS doesn't say whether this Mac is locked. While that is so, nothing that is copied here is sent")
        }
        // Copied before the lock, they may wait for the keyboard until after it.
        step(copiedFiles.look(marker: marker, keyboard: locked == false && mayAnnounceFiles()))
        switch lockGate.poll(locked: locked, changed: echo.isNews(marker: marker)) {
        case .look: break
        case .ask: return
        case .keep:
            echo.baseline(marker: marker)
            return staysHere()
        }
        guard echo.changed(marker: marker) else { return }
        saidLocked = false
        let t0 = Date(), watch = ClipboardLockWatch(ask: isLockedMeanwhile)
        let content = ClipboardPasteboard.read(pb, syncConcealed: syncConcealed, files: onFiles != nil && takesFiles(), formats: formats)
        let wasLocked = watch.end()
        if Date().timeIntervalSince(t0) > 0.5 {
            log(String(format: "reading the pasteboard took %.1f s (privacy alert or huge content?)", Date().timeIntervalSince(t0)))
        }
        guard pb.changeCount == marker else {
            if wasLocked {  // perhaps copied then
                echo.baseline(marker: pb.changeCount)
                staysHere()
            }
            return
        }
        if let urls = content?.fileURLs {
            unsent()  // before they are announced
            guard isLocked() == false else { return lockedMeanwhile() }
            return step(copiedFiles.copied(urls, marker: marker, keyboard: mayAnnounceFiles()))
        }
        // One empty read may be a copy in progress (`emptyMarker`).
        if content != .clear || emptyMarker == marker { step(copiedFiles.replaced()) }
        guard let content else { return unsent() }
        if case .clear = content {
            guard emptyMarker == marker else { emptyMarker = marker; echo.recheck(); return }
            guard privacyNegotiated else { return }
        }
        if case let .skipped(why) = content {
            log(why)
            return unsent()
        }
        guard content.isTaken(formats: formats) else {
            log("the other computer doesn't take this kind of content, not sent")
            return unsent()
        }
        guard let hash = content.hash else { return }
        let look = content.look, at = follows
        guard echo.wouldSend(hash: hash, look: look) else { return }
        let deliver: (Result<ClipboardData, ClipboardRefusal>) -> Void = { [weak self] result in
            guard let self, !self.stopped, self.follows == at, pb.changeCount == marker else { return }
            switch result {
            case var .success(c):
                guard c.privacy != .concealed || self.syncConcealed else { return self.unsent() }
                guard self.isLocked() == false else { return self.lockedMeanwhile() }
                // Until this point a second copy of the same image or text must still count as new.
                guard self.echo.shouldSend(hash: hash, look: look, marker: marker) else { return }
                guard self.sending(at: at, {
                    c.seq = self.nextSeq()
                    self.sendMessage(c)
                }) else { return }
                self.sentSecret = c.privacy == .concealed ? marker : nil
                self.log("-> \(self.peerName): \(c.summary)")
                self.transferred(c, sent: true)
            case let .failure(r):
                self.log(r.reason)
                self.unsent()
            }
        }
        if content.needsConversion {
            work.async { [maxBytes, formats] in
                let result = content.message(seq: 0, maxBytes: maxBytes, formats: formats)
                DispatchQueue.main.async { deliver(result) }
            }
        } else { deliver(content.message(seq: 0, maxBytes: maxBytes)) }
    }

    /// What was copied isn't sent, because this Mac is locked. The other computer still loses a secret or
    /// files that it replaced.
    private func staysHere() {
        if !saidLocked { log("this Mac is locked or shows a protected screen, so what is copied on it isn't sent") }
        saidLocked = true
        emptyMarker = nil
        step(copiedFiles.replaced())
        unsent()
    }

    /// The same for what was read already. The next poll looks at it again: if macOS just didn't answer, it
    /// goes then.
    private func lockedMeanwhile() {
        echo.recheck()
    }

    private func nextSeq() -> UInt32 {
        seq &+= 1
        if seq == 0 { seq = 1 }
        return seq
    }

    // MARK: Files copied on the peer (§6.7, §6.8)

    /// This Mac's pasteboard when a copy arrived from the peer. Later local copies stay.
    /// For files this can outlive a connection. Main thread.
    final class Since: @unchecked Sendable {
        fileprivate var at: Int
        fileprivate init(_ at: Int) { self.at = at }
    }

    /// Main thread: a copy arrived from the peer just now.
    func since() -> Since { Since(pasteboard.changeCount) }

    /// Main thread: nothing was copied on this Mac since then.
    private func isOlder(than since: Since) -> Bool {
        let now = pasteboard.changeCount
        return now == since.at || now == cleared || now == promised?.at || echo.owns(marker: now)
    }

    /// Puts them on this Mac's pasteboard, after everything received until now. `files` is asked then: nil = there are
    /// none, and the last ones go. `again`: only in the place of the last ones, if they are still there.
    /// A local copy made while the folder was being prepared stays, even on the first try. Any thread.
    func promise(again: Bool = false, since: Since? = nil, _ files: @escaping () -> PastePromise?) {
        work.async { DispatchQueue.main.async { [self] in
            guard !stopped, allowReceive else { return }
            follow()
            guard Self.isOn(follows), let files = files() else { return takeBack() }
            if again, promised?.at != pasteboard.changeCount { return }
            if let since, !isOlder(than: since) { return takeBack() }
            let marker = files.write(to: pasteboard)
            echo.baseline(marker: marker)
            echo.forget()
            secret = nil
            sentSecret = nil
            promised = (marker, files)
            since?.at = marker
            step(copiedFiles.replaced())
            if !again { log("<- \(peerName): files were copied there, and can be pasted here") }
        } }
    }

    /// Files were copied on the peer, but can't be pasted here, or not yet. What is on this Mac's pasteboard from before
    /// goes: ⌘V would paste it as if it was that copy. What was copied here since then stays. After everything received
    /// until now; `current`: whether they are still what was copied last on the peer. Any thread.
    func withdraw(_ since: Since, if current: @escaping () -> Bool) {
        work.async { DispatchQueue.main.async { [self] in
            guard !stopped, allowReceive, current() else { return }
            follow()
            guard Self.isOn(follows) else { return takeBack() }
            guard isOlder(than: since) else { return takeBack() }
            promised = nil
            if pasteboard.changeCount != cleared {
                clear()
                log("<- \(peerName): files were copied there, but can't be pasted here for now. What was on the clipboard before is gone")
            }
            since.at = pasteboard.changeCount
            // As if the files were there: the peer has a newer copy than what was sent.
            echo.forget()
            secret = nil
            sentSecret = nil
            step(copiedFiles.replaced())
        } }
    }

    /// Main thread: they can't be pasted any more. What is being pasted goes on.
    private func takeBack() {
        guard let at = promised?.at else { return }
        promised = nil
        guard pasteboard.changeCount == at else { return }
        clear()
    }

    /// Main thread. The peer doesn't hear of it: this isn't something that the person did.
    private func clear() {
        let marker = pasteboard.clearContents()
        echo.baseline(marker: marker)
        cleared = marker
    }

    // MARK: Peer -> local

    /// Apply a clipboard received from the peer. Callable from any thread.
    func apply(_ c: ClipboardData) {
        guard allowReceive else { return log("<- \(peerName): dropped (this session doesn't allow the \(peerName)'s clipboard)") }
        guard c.privacy == .ordinary || privacyNegotiated else { return }
        let (at, marker) = switchLock.withLock { (change, polledMarker) }
        guard Self.isOn(at) else { return }
        if Thread.isMainThread { prepare(c, at: at, received: since()) }
        else {
            DispatchQueue.main.async {
                // Receive-only sessions don't poll the local pasteboard.
                self.prepare(c, at: at, received: marker.map(Since.init) ?? self.since())
            }
        }
    }

    /// Remember the local copy before queuing any work. An earlier write by this session
    /// may finish in the meantime, so a burst of incoming copies still applies in order.
    private func prepare(_ c: ClipboardData, at: UInt32, received: Since) {
        guard !stopped, switchLock.withLock({ change }) == at else { return }
        work.async { [self] in
            switch ClipboardPasteboard.prepare(c) {
            case let .failure(r): log("\(r.reason) (seq \(c.seq))")
            case let .success((data, tiff)):
                let hash = ClipboardEchoGuard.hash(data)
                DispatchQueue.main.async { [self] in
                    guard !stopped, switchLock.withLock({ change }) == at else { return }
                    follow()
                    let pb = pasteboard
                    guard isOlder(than: received) else { return }
                    if data.privacy == .clear && !echo.owns(marker: pb.changeCount) { return }
                    guard echo.shouldApply(hash: hash, formatted: data.isFormatted, marker: pb.changeCount) else {
                        return log("<- \(peerName): \(data.summary) already on the pasteboard, kept as is")
                    }
                    // Only content we wrote is ours: a failed write must not claim the pasteboard.
                    guard let marker = ClipboardPasteboard.write(data, tiff: tiff, to: pb) else {
                        return log("<- \(peerName): \(data.summary) not applied (can't mark it concealed)")
                    }
                    echo.didApply(hash: hash, formatted: data.isFormatted, marker: marker)
                    secret = data.privacy == .concealed ? marker : nil
                    sentSecret = nil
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
