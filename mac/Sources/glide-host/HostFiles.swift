import AppKit
import Foundation
import GlideCore
import UserNotifications

/// Resolved file-transfer settings.
struct HostFileConfig {
    var enabled = true
    var receive = true
    /// Paired computers may look through the folders here (PROTOCOL.md §15).
    var folders = FileSettings.showsFolders(nil)
    var downloadDir = FileManager.default.homeDirectoryForCurrentUser.appendingPathComponent("Downloads/Glide", isDirectory: true)
    var limits = FileLimits()

    init() {}
    init(_ s: FileSettings?) {
        guard let s else { return }
        enabled = s.enabled ?? true
        receive = s.receive ?? true
        folders = FileSettings.showsFolders(s)
        if let d = s.downloadDir, !d.trimmingCharacters(in: .whitespaces).isEmpty {
            downloadDir = URL(fileURLWithPath: (d as NSString).expandingTildeInPath, isDirectory: true)
        }
        limits = FileLimits(maxTotalBytes: s.maxTotalBytes ?? limits.maxTotalBytes, maxFiles: s.maxFiles ?? limits.maxFiles)
    }
}

/// One session's file transfers: the engine, wired to the channel with chunk pacing, plus the
/// pasteboard pull (Ctrl+Alt+Shift+V on the viewer).
final class SessionFiles: @unchecked Sendable {
    let engine: FileTransferEngine
    /// Files copied here, pasted on the viewer's PC (§6.7). nil unless negotiated.
    let copied: FileClipHost?
    /// Files copied on the viewer's computer, pasted here (§6.8). nil unless negotiated.
    private(set) var pasteHere: PasteHere?
    let sessionId: Int
    let viewerName: String
    let config: HostFileConfig
    /// Chunks only go out while the connection's backlog is below this (video first).
    static let bulkBacklogLimit = 256 * 1024
    /// FileCaps flags (managed sessions narrow them to the session's permissions).
    let capsFlags: UInt32
    /// Mac -> viewer allowed (managed sessions: files `to_viewer` or `both`).
    let allowSend: Bool
    /// Clipboard sync is on here (Settings → Sharing). Copied files are what is on the clipboard.
    let clipboardOn: Bool
    /// Everything sent and received, however it ended (managed sessions: the audit event).
    /// `partial`: only a part of that one file was sent.
    var onAudit: ((_ sent: Bool, _ count: Int, _ bytes: UInt64, _ names: [String], _ partial: Bool) -> Void)?
    /// What `pull` and `copied` ask, for tests.
    var isLocked: () -> Bool = { ScreenLock.isLocked }
    /// Transfers that wait for their viewer to come back (PROTOCOL.md §6.9).
    static let kept = overTold(KeptTransfers())
    /// Those of connections that are only for files (§15.1): the same viewer can have the screen as well.
    static let keptAlone = overTold(KeptTransfers(beside: kept))
    /// Nothing goes on any more: for `peer`, or for anybody.
    static func forgetKept(_ peer: FilePeer? = nil) { kept.forget(peer); keptAlone.forget(peer); keptPastes.forget(peer); keptClips.forget(peer) }
    /// Where files copied on viewers' computers are pasted here.
    static let keptPastes = KeptPastes<PasteHere> { $0.end() }
    /// The lists of files copied here that viewers may still be pasting.
    static let keptClips = KeptClips()
    /// Who is told about viewers that look through this Mac's files.
    static let visits = HostVisits { HostNotifier.shared.tell($0) }

    private static func overTold(_ k: KeptTransfers) -> KeptTransfers {
        k.onOver = { incoming in
            glideFilesLog("files: a transfer didn't go on")
            // This Mac never hears whether an older viewer got everything, and nobody here asked for it.
            guard incoming else { return }
            HostStatus.shared.addTransfer(.init(incoming: true, files: 0, bytes: 0, items: [], ok: false, text: "The connection was lost", date: Date()))
            HostStatus.shared.update { _ in }
        }
        return k
    }

    /// The viewer may look through the folders here.
    struct Folders {
        /// The connection is only for files.
        var alone: Bool
        /// The switch, as it is now.
        var allowed: () -> Bool
        var tell: (FolderMessage, _ sent: (() -> Void)?) -> Void
    }
    private var window: HostFileWindow?
    /// Whom the person here is told about.
    private let visitor: FilesVisitor?
    private let peer: FilePeer?
    /// Which connection of `pasteHere` this is.
    private var pasteConnection = 0
    /// Everything of `pasteHere` that belongs to this session was told.
    private let toldAll = Flag()
    private final class Flag: @unchecked Sendable {
        private let lock = NSLock()
        private var on = false
        func set() { lock.withLock { on = true } }
        var isSet: Bool { lock.withLock { on } }
    }
    lazy var pasteboard = NSPasteboard.general
    /// A `pull` waits for the main thread. It answers those that come meanwhile, too.
    private var pulling = false
    private let pullLock = NSLock()

    /// `send(message, onSent)`: `onSent` (chunks and clip listings) runs once the bytes left the send queue.
    /// `peer`: whose transfers these are, for the next session. nil = none goes on. `folders`: used if `capsFlags` has
    /// the bit for it. A connection only for files has no menu and no clipboard, so nothing is sent but what was picked.
    init(sessionId: Int, viewerName: String, config: HostFileConfig, peer: FilePeer? = nil, capsFlags: UInt32? = nil, allowSend: Bool = true, clipboardOn: Bool = true, folders: Folders? = nil,
         send: @escaping (FileMessage, (() -> Void)?) -> Void, backlog: @escaping () -> Int) {
        self.sessionId = sessionId
        self.viewerName = viewerName
        self.config = config
        let flags = capsFlags ?? ((config.receive ? FileMessage.capsReceive : 0) | FileMessage.capsSend)
        let alone = folders?.alone == true, pastes = flags & FileMessage.capsPaste != 0 && !alone
        let goesOn = !alone && flags & (FileMessage.capsPaste | FileMessage.capsClip) != 0
        self.capsFlags = flags | (peer != nil ? FileMessage.capsResume | (goesOn ? FileMessage.capsPasteResume : 0) : 0)
        self.allowSend = allowSend && !alone
        self.clipboardOn = clipboardOn && !alone
        self.peer = peer
        visitor = peer.map { FilesVisitor(id: sessionId, key: $0.key, name: viewerName) }
        engine = FileTransferEngine(config: .init(downloadDir: config.downloadDir, limits: config.limits, receive: config.receive, hostRole: true, kept: alone ? Self.keptAlone : Self.kept))
        engine.config.send = allowSend
        engine.config.sendCopied = self.clipboardOn
        copied = flags & FileMessage.capsClip != 0 ? FileClipHost(limits: config.limits) : nil
        engine.send = { [weak e = engine] m, bulk in send(m, bulk ? { e?.kick() } : nil) }
        engine.canSendBulk = { backlog() < SessionFiles.bulkBacklogLimit }
        // The viewer advertises no limits of its own: it declines what it won't take.
        engine.peerLimits = FileLimits(maxTotalBytes: .max, maxFiles: .max)
        engine.onEvent = { [weak self] e in self?.on(e) }
        if let peer { engine.identify(peer) }
        engine.withheldCopied = { [weak self] in
            // Its nil means that they may be sent, so `self?.` won't do.
            guard let self else { return Self.locked }
            return self.withheldCopied()
        }
        if let c = copied {
            c.send = { [weak c] m, bulk in
                if case let .clipListing(clip, _, _, _, _) = m {
                    send(m, { c?.listingSent(clip) })
                } else {
                    send(m, bulk ? { c?.kick() } : nil)
                }
            }
            c.canSendBulk = engine.canSendBulk
            c.isLocked = { [weak self] in self?.isLocked() ?? true }
            c.onEvent = { [weak self] e in self?.on(e) }
            c.setCaps(self.capsFlags)
            if let peer, !alone { c.goOn(from: Self.keptClips, as: peer) }
        } else if let peer, !alone {
            // What isn't allowed in this session doesn't wait for another one.
            Self.keptClips.forget(peer)
        }
        if pastes {
            let tell: (FilePaste.Event) -> Void = { [weak self, toldAll] e in if let self, !toldAll.isSet { self.on(e) } else { Self.unheard(e) } }
            let new = { PasteHere(.host, limits: config.limits, tell: tell) }
            let here = peer.map { Self.keptPastes.take($0, by: self, new) } ?? new()
            // The last connection of this viewer may still be ending.
            here.paste.lost()
            here.tell(tell)
            here.paste.set(config.limits)
            pasteConnection = here.paste.connected { send($0, nil) }
            if let peer { here.paste.identify(peer) }
            here.paste.setCaps(self.capsFlags)
            pasteHere = here
        } else if let peer, !alone {
            // What isn't allowed in this session doesn't wait for another one.
            Self.keptPastes.forget(peer)
        }
        if let folders, let visitor, flags & FileMessage.capsFolders != 0 {
            let host = HostFileWindow.Host(
                allowed: folders.allowed, locked: { [weak self] in self?.isLocked() ?? true },
                looked: { if !alone { Self.visits.looked(visitor) } }, log: { [weak self] s in self?.log(s) })
            // Where Glide keeps its keys and settings, also when another folder is set for this run.
            let own = [HostConfig.dir, ViewerPaths.directory, FileManager.default.homeDirectoryForCurrentUser.appendingPathComponent("Library/Application Support/Glide", isDirectory: true)]
            window = HostFileWindow(.here(own: own), ways: .init(get: allowSend, put: config.receive), engine: engine, host: host, tell: folders.tell)
        }
    }

    /// The viewer looks through the folders here, or asks for something in them.
    func handle(_ m: FolderMessage) { window?.handle(m) }

    /// Files are on their way, so nobody else should take this Mac.
    var moves: Bool { engine.busy || !progress.isEmpty }

    /// PRIVACY.md: no log names a file, and the reason can. The menu's Recent Transfers has it.
    private static let failedText = "a transfer failed (the menu's Recent Transfers says why)"

    func log(_ s: String) { glideFilesLog("session \(sessionId): files: \(s)") }

    /// FileCaps for the viewer (sent right after ServerHello).
    var caps: FileMessage {
        .caps(flags: capsFlags,
              maxTotalBytes: config.limits.maxTotalBytes, maxFiles: UInt32(clamping: config.limits.maxFiles))
    }

    var progress: [FileTransferEngine.Progress] { engine.progress + (copied?.progress ?? []) + (pasteHere?.paste.progress ?? []) }

    func cancelAll() {
        engine.cancelAll()
        copied?.cancelAll()
        pasteHere?.paste.cancelAll()
    }

    func handle(_ m: FileMessage) {
        if let copied, FileClipHost.wants(m) { return copied.handle(m) }
        if let p = pasteHere?.paste, p.wants(m) { return p.handle(m) }
        switch m {
        // About pastes that can't go on in this session (§6.9). A list that isn't kept gets the same answer.
        case let .resume(id, _, _, _) where FileMessage.isFetchId(id) || FileMessage.isHostFetchId(id):
            engine.send(.resumeAt(id: id, status: FileStatus.nothing, detail: "", index: 0, offset: 0), false)
        case _ where FileClipHost.wants(m): break
        case .pull: pull()
        case let .offer(id, total, files):
            log("<- offer \(String(format: "%08x", id)): \(FileOffers.fileText(files.count)), \(FileOffers.byteText(total))")
            engine.handle(m)
        default: engine.handle(m)
        }
    }

    func send(_ urls: [URL]) {
        guard allowSend else { return log("not sending: this session doesn't allow files to the viewer") }
        log("sending \(urls.count) item(s)")
        engine.sendItems(urls)
    }

    /// `done` runs once `onAudit` was told of everything. Until then this object stays, though the
    /// session lets go of it.
    /// `lost`: transfers may go on in the next session.
    func stop(lost: Bool = false, _ done: (() -> Void)? = nil) {
        window?.stop()
        let pastes = DispatchGroup()
        if let here = pasteHere { stop(here, lost: lost, pastes) }
        pastes.enter()
        if let copied { copied.stop(lost: lost) { pastes.leave() } } else { pastes.leave() }
        engine.stop(lost: lost) { pastes.notify(queue: self.engine.queue) { withExtendedLifetime(self) { done?() } } }
    }

    /// Ends what is pasted here, or keeps it for the next session of the same viewer. `told`: done once the audit has it.
    private func stop(_ here: PasteHere, lost: Bool, _ told: DispatchGroup) {
        // Another session of the viewer may have it already. That one goes on with it, unless it was ended here.
        if !here.paste.ended(pasteConnection, lost: lost), !lost { here.paste.cancelAll() }
        told.enter()
        here.paste.flush { [self] in toldAll.set(); told.leave() }
        guard peer != nil else { return here.end() }
        Self.keptPastes.leave(here, by: self, keep: lost && here.paste.waits)
    }

    /// Nobody is connected: a paste that waited is over.
    private static let unheard: (FilePaste.Event) -> Void = { e in
        let why: String
        switch e {
        case let .failed(w): why = w
        case let .broken(w): why = w; HostNotifier.shared.cantPaste(w)
        default: return
        }
        glideFilesLog("files: \(failedText)")
        HostStatus.shared.addTransfer(.init(incoming: true, files: 0, bytes: 0, items: [], ok: false, text: why, date: Date()))
        HostStatus.shared.update { _ in }
    }

    private static let locked = "The other computer is locked"
    static let clipboardOff = "Clipboard sync is turned off on the other computer, so it doesn't send copied files"

    /// The viewer asked for the files copied in Finder.
    func pull() {
        guard allowSend else {
            engine.send(.pullResult(status: FileStatus.declined, detail: "This session doesn't allow files to the viewer"), false)
            return
        }
        guard clipboardOn else {
            log("pull: clipboard sync is off on this Mac (Settings → Sharing), the copied files weren't sent")
            engine.send(.pullResult(status: FileStatus.declined, detail: Self.clipboardOff), false)
            return
        }
        guard pullLock.withLock({ () -> Bool in defer { pulling = true }; return !pulling }) else { return }
        DispatchQueue.main.async { [self] in
            pullLock.withLock { pulling = false }
            // Whoever connects to a locked Mac hasn't unlocked it yet, so what was copied before the
            // lock isn't theirs to take.
            guard !isLocked() else {
                log("pull: this Mac is locked, the copied files weren't sent")
                engine.send(.pullResult(status: FileStatus.declined, detail: Self.locked), false)
                return
            }
            // What was copied on another computer isn't on this one.
            let promised = pasteboard.types?.contains(ClipboardPasteboard.promisedType) == true
            let urls = promised ? [] : (pasteboard.readObjects(forClasses: [NSURL.self], options: [.urlReadingFileURLsOnly: true]) as? [URL]) ?? []
            if urls.isEmpty {
                log("pull: no files on the pasteboard")
                engine.send(.pullResult(status: FileStatus.nothing, detail: "No files on the Mac clipboard — copy them in Finder first"), false)
                return
            }
            guard !engine.isFull else {
                log("pull: too much waits to be sent already")
                engine.send(.pullResult(status: FileStatus.busy, detail: ""), false)
                return
            }
            log("pull: sending \(urls.count) copied item(s)")
            engine.send(.pullResult(status: FileStatus.ok, detail: ""), false)
            engine.sendItems(urls, withheld: engine.withheldCopied)
        }
    }

    /// Why no further file is sent that was copied here.
    private func withheldCopied() -> String? {
        guard isLocked() else { return nil }
        log("pull: this Mac is locked, the rest of the copied files isn't sent now")
        return Self.locked
    }

    private func on(_ e: FilePaste.Event) {
        switch e {
        case .changed: return
        case let .pasted(files, bytes, names):
            log("pasted here: \(FileOffers.fileText(files)) (\(FileOffers.byteText(bytes)))")
            onAudit?(false, files, bytes, names, false)
            HostStatus.shared.addTransfer(.init(incoming: true, files: files, bytes: bytes, items: [], ok: true, text: nil, date: Date()))
        case let .failed(why):
            log(Self.failedText)
            HostStatus.shared.addTransfer(.init(incoming: true, files: 0, bytes: 0, items: [], ok: false, text: why, date: Date()))
        case let .broken(why):
            on(FilePaste.Event.failed(why))
            return HostNotifier.shared.cantPaste(why)
        case .info: log("a note about a paste (not logged: it can name files)")
        case .quiet:
            log("a paste waits: the viewer is connected but sends nothing")
            HostNotifier.shared.cantPaste(FilePaste.quietText)
        }
        HostStatus.shared.update { _ in }  // refresh the menu
    }

    private func on(_ e: FileClipHost.Event) {
        switch e {
        case .started: break  // only told about at the viewer's end
        case let .sent(files, bytes, names, partial):
            log("sent for a paste: \(partial ? "part of a file" : FileOffers.fileText(files)) (\(FileOffers.byteText(bytes)))")
            onAudit?(true, files, bytes, names, partial)
        case let .pasted(files, bytes):
            log("pasted on the viewer: \(FileOffers.fileText(files)) (\(FileOffers.byteText(bytes)))")
            HostStatus.shared.addTransfer(.init(incoming: false, files: files, bytes: bytes, items: [], ok: true, text: nil, date: Date()))
        case let .failed(why):
            log(Self.failedText)
            HostStatus.shared.addTransfer(.init(incoming: false, files: 0, bytes: 0, items: [], ok: false, text: why, date: Date()))
        case let .info(m): log(m)
        }
        HostStatus.shared.update { _ in }  // refresh the menu
    }

    private func on(_ e: FileTransferEngine.Event) {
        switch e {
        case let .started(incoming, files, bytes):
            log("\(incoming ? "receiving" : "sending") \(FileOffers.fileText(files)) (\(FileOffers.byteText(bytes)))")
        case let .received(files, bytes, _, items):
            HostStatus.shared.addTransfer(.init(incoming: true, files: files, bytes: bytes, items: items, ok: true, text: nil, date: Date()))
        // Also when the rest of them didn't come.
        case let .arrived(files, bytes, dir, items):
            log("received \(FileOffers.fileText(files)) (\(FileOffers.byteText(bytes)))")
            if let visitor {
                Self.visits.gotFiles(visitor, files: files, dir: dir, items: items)
            } else {
                HostNotifier.shared.received(files: files, bytes: bytes, items: items, from: viewerName)
            }
        case let .sent(files, bytes):
            log("viewer saved \(FileOffers.fileText(files)) (\(FileOffers.byteText(bytes)))")
            HostStatus.shared.addTransfer(.init(incoming: false, files: files, bytes: bytes, items: [], ok: true, text: nil, date: Date()))
        case let .transferred(incoming, t):
            if t.partial { log("sent part of a file (\(FileOffers.byteText(t.bytes)))") }
            onAudit?(!incoming, t.files, t.bytes, t.names, t.partial)
        case let .failed(why):
            log(Self.failedText)
            HostStatus.shared.addTransfer(.init(incoming: false, files: 0, bytes: 0, items: [], ok: false, text: why, date: Date()))
        case .info: log("a note about a transfer (not logged: it can name files)")
        case .paused: log("the connection is gone, transfers wait for the viewer to come back")
        case let .goesOn(incoming, files, bytes): log("a transfer goes on: \(incoming ? "receiving" : "sending") \(FileOffers.fileText(files)) (\(FileOffers.byteText(bytes)))")
        }
        HostStatus.shared.update { _ in }  // refresh the menu
    }
}

/// macOS notifications for received files ("Received 3 files — Show in Finder") and for computers that look through
/// the files here ("Mac is looking at files on this computer — Disconnect"). Only works from
/// the app bundle (the LaunchAgent); a bare binary has no bundle identifier and skips them. The
/// menu bar's "Recent Transfers" submenu is always available as the fallback.
final class HostNotifier: NSObject, UNUserNotificationCenterDelegate, @unchecked Sendable {
    static let shared = HostNotifier()
    static let category = "glide.files.received"
    static let revealAction = "reveal"
    /// Another computer gave this Mac a server (HostAway.swift).
    static let serverCategory = "glide.away.given"
    /// That server isn't used any more.
    static let serverGoneCategory = "glide.away.gone"
    static let turnOffAction = "turn-off"
    /// A computer has the files here open without the screen, and can be disconnected; or beside it.
    static let openCategory = "glide.files.open", lookCategory = "glide.files.look"
    static let disconnectAction = "disconnect"
    private var ready = false
    /// Ends that connection for files. Set by Hosting.
    var onDisconnect: ((_ id: Int) -> Void)?
    /// Connections count from 1 at each start, so a notification from an earlier run ends nothing.
    private let run = UUID().uuidString

    /// UNUserNotificationCenter raises if the process has no app bundle.
    var available: Bool { Bundle.main.bundleIdentifier != nil && Bundle.main.bundleURL.pathExtension == "app" }

    /// Main thread, at launch (so a click on a notification is delivered to us).
    func setUp() {
        guard available, !ready else { return }
        ready = true
        let c = UNUserNotificationCenter.current()
        c.delegate = self
        let reveal = UNNotificationAction(identifier: Self.revealAction, title: "Show in Finder", options: [.foreground])
        let off = UNNotificationAction(identifier: Self.turnOffAction, title: "Turn Off", options: [])
        let end = UNNotificationAction(identifier: Self.disconnectAction, title: "Disconnect", options: [])
        c.setNotificationCategories([
            UNNotificationCategory(identifier: Self.category, actions: [reveal], intentIdentifiers: []),
            UNNotificationCategory(identifier: Self.openCategory, actions: [end], intentIdentifiers: []),
            UNNotificationCategory(identifier: Self.lookCategory, actions: [], intentIdentifiers: []),
            UNNotificationCategory(identifier: Self.serverCategory, actions: [off], intentIdentifiers: []),
        ])
    }

    /// The menu says the same until somebody has seen it.
    func server(_ n: HostAway.Notice) {
        guard available else { return }
        DispatchQueue.main.async { [self] in
            setUp()
            let c = UNUserNotificationCenter.current()
            c.requestAuthorization(options: [.alert, .sound]) { granted, _ in
                guard granted else { return }
                let content = UNMutableNotificationContent()
                content.title = n.title
                content.body = n.text
                content.categoryIdentifier = n.server == nil ? Self.serverGoneCategory : Self.serverCategory
                c.add(UNNotificationRequest(identifier: Self.serverCategory, content: content, trigger: nil))
            }
        }
    }

    private func openId(_ id: Int) -> String { "\(Self.openCategory).\(run).\(id)" }

    /// PROTOCOL.md §15.5. Without notifications, the menu-bar icon and its menu have to be enough.
    func tell(_ n: HostVisits.Notice) {
        let content = UNMutableNotificationContent()
        let id: String
        switch n {
        case let .looks(who, alone):
            content.title = who.looks
            content.body = HostVisits.theSwitch
            content.categoryIdentifier = alone ? Self.openCategory : Self.lookCategory
            content.userInfo = ["run": run, "connection": who.id]
            content.sound = .default
            id = openId(who.id)
        case let .over(who): return closed(who)
        case let .more(text):
            content.title = text
            content.body = HostVisits.theSwitch
            content.categoryIdentifier = Self.lookCategory
            id = UUID().uuidString
        case let .arrived(text, items):
            content.title = text
            content.body = "Click to show in Finder"
            content.categoryIdentifier = Self.category
            content.userInfo = ["paths": items.map(\.path)]
            id = UUID().uuidString
        }
        show(content, id)
    }

    /// Main thread: notifications that are on their way to the screen, and what they become if that visit is over
    /// before they are there.
    private var coming: [String: UNNotificationContent?] = [:]

    /// That connection for files is over, so its notification has nothing to disconnect any more. It stays, for
    /// somebody who comes back to this Mac later, unless they have closed it.
    private func closed(_ who: FilesVisitor) {
        guard available else { return }
        let c = UNMutableNotificationContent(), id = openId(who.id)
        c.title = who.lookedAt
        c.body = HostVisits.theSwitch
        c.categoryIdentifier = Self.lookCategory
        c.interruptionLevel = .passive
        DispatchQueue.main.async { [self] in
            if coming[id] != nil { coming[id] = .some(c); return }
            replace(id, c)
        }
    }

    private func replace(_ id: String, _ content: UNNotificationContent) {
        let c = UNUserNotificationCenter.current()
        c.getDeliveredNotifications { all in
            guard all.contains(where: { $0.request.identifier == id }) else { return }
            c.add(UNNotificationRequest(identifier: id, content: content, trigger: nil)) { err in
                if let err { log("files: notification failed: \(err.localizedDescription)") }
            }
        }
    }

    /// Main thread: `id` is there, or won't be.
    private func came(_ id: String) {
        if let after = coming.removeValue(forKey: id), let after { replace(id, after) }
    }

    private func show(_ content: UNNotificationContent, _ id: String) {
        guard available else { return }
        DispatchQueue.main.async { [self] in
            setUp()
            let c = UNUserNotificationCenter.current(), done = { DispatchQueue.main.async { [self] in came(id) } }
            coming[id] = .some(nil)
            c.requestAuthorization(options: [.alert, .sound]) { granted, err in
                guard granted else {
                    done()
                    log("files: notifications not allowed (\(err?.localizedDescription ?? "denied in System Settings > Notifications")); see the menu-bar icon")
                    return
                }
                c.add(UNNotificationRequest(identifier: id, content: content, trigger: nil)) { err in
                    if let err { log("files: notification failed: \(err.localizedDescription)") }
                    done()
                }
            }
        }
    }

    /// Files copied on the computer that controls this Mac. A newer one takes the place of the last.
    func cantPaste(_ text: String) {
        let content = UNMutableNotificationContent()
        content.title = "Pasting copied files"
        content.body = text
        show(content, "glide.files.paste")
    }

    func received(files: Int, bytes: UInt64, items: [URL], from viewer: String) {
        let content = UNMutableNotificationContent()
        content.title = "Received \(FileOffers.fileText(files))"
        let names = items.prefix(3).map(\.lastPathComponent).joined(separator: ", ") + (items.count > 3 ? ", …" : "")
        content.body = "\(names) (\(FileOffers.byteText(bytes))) from \(viewer) — click to show in Finder"
        content.categoryIdentifier = Self.category
        content.userInfo = ["paths": items.map(\.path)]
        show(content, UUID().uuidString)
    }

    func userNotificationCenter(_ center: UNUserNotificationCenter, willPresent notification: UNNotification,
                                withCompletionHandler completionHandler: @escaping (UNNotificationPresentationOptions) -> Void) {
        completionHandler(notification.request.content.interruptionLevel == .passive ? [.list] : [.banner, .list, .sound])
    }

    func userNotificationCenter(_ center: UNUserNotificationCenter, didReceive response: UNNotificationResponse,
                                withCompletionHandler completionHandler: @escaping () -> Void) {
        if [Self.serverCategory, Self.serverGoneCategory].contains(response.notification.request.content.categoryIdentifier) {
            DispatchQueue.main.async {
                switch response.actionIdentifier {
                case Self.turnOffAction: HostAway.shared.turnOff()
                case UNNotificationDefaultActionIdentifier: Hosting.shared.actions.showSettings(.thisComputer)
                default: break
                }
            }
            return completionHandler()
        }
        let info = response.notification.request.content.userInfo
        let paths = info["paths"] as? [String] ?? []
        if response.actionIdentifier == Self.disconnectAction {
            if info["run"] as? String == run, let id = info["connection"] as? Int {
                DispatchQueue.main.async { [self] in onDisconnect?(id) }
            }
        } else if response.actionIdentifier != UNNotificationDismissActionIdentifier {
            DispatchQueue.main.async { Self.reveal(paths.map { URL(fileURLWithPath: $0) }) }
        }
        completionHandler()
    }

    /// Select the items in Finder (never opens them).
    static func reveal(_ urls: [URL]) {
        let existing = urls.filter { FileManager.default.fileExists(atPath: $0.path) }
        if existing.isEmpty { return }
        NSWorkspace.shared.activateFileViewerSelecting(existing)
    }
}

/// The host's global `log` (Encoder.swift), reachable from types that define their own `log`.
private func glideFilesLog(_ s: String) { log(s) }
