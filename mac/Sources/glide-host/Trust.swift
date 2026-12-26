import AppKit
import CryptoKit
import Foundation
import GlideCore

/// Security v2 on the host (docs/PROTOCOL.md §2): the host's static key, the paired-viewer list,
/// the pairing window with its code confirmation (menu-bar alert or `glide-host --pair` over the
/// control socket), and the rate limiter.

/// The host's long-term X25519 key: `host-key` (64 hex chars) in the 0700 config folder, mode
/// 0600. A file rather than the Keychain on purpose: the host runs as a LaunchAgent on a usually
/// headless Mac, and a legacy-keychain item is bound to the code signature, so a rebuilt/re-signed
/// binary (or the CLI) could trigger an "allow access" prompt nobody can click; the data-protection
/// keychain needs a provisioning-profile entitlement this app doesn't have. Same-user code can read
/// the file, but same-user code could also replace the app itself. FileVault protects it at rest.
enum HostIdentity {
    static var url: URL { HostConfig.dir.appendingPathComponent("host-key") }

    /// Loads the key, creating it on first run. A present but unreadable file is fatal: silently
    /// replacing it would make every paired viewer report "host key changed".
    /// `retry`: read again once if another process created the file first.
    static func loadOrCreate(retry: Bool = true) throws -> Curve25519.KeyAgreement.PrivateKey {
        if let d = try? Data(contentsOf: url) {
            let s = String(decoding: d, as: UTF8.self).trimmingCharacters(in: .whitespacesAndNewlines)
            guard s.count == 64, let raw = Data(hex: s), raw.count == 32,
                  let k = try? Curve25519.KeyAgreement.PrivateKey(rawRepresentation: raw) else {
                throw NSError(domain: "glide", code: 1, userInfo: [NSLocalizedDescriptionKey: "\(url.path) is not a valid key (move it away to create a new one; all viewers must then pair again)"])
            }
            return k
        }
        // Something is there (lstat: a dangling symlink counts) but can't be read.
        guard !ConfigFile.entryExists(url) else {
            throw NSError(domain: "glide", code: 2, userInfo: [NSLocalizedDescriptionKey: "cannot read \(url.path)"])
        }
        let k = Curve25519.KeyAgreement.PrivateKey()
        // Created 0600 from the start, published only once complete, and never over a key another
        // process (the CLI, a second launch) created meanwhile: then that one is used.
        let created: Bool
        do { created = try ConfigFile.writeAtomically(Data((k.rawRepresentation.hex + "\n").utf8), to: url, replace: false) } catch {
            throw NSError(domain: "glide", code: 3, userInfo: [NSLocalizedDescriptionKey: "cannot write \(url.path): \(error)"])
        }
        if !created {
            guard retry else { throw NSError(domain: "glide", code: 2, userInfo: [NSLocalizedDescriptionKey: "cannot read \(url.path)"]) }
            return try loadOrCreate(retry: false)
        }
        log("identity: created this Mac's key \(GlideHandshake.fingerprint(k.publicKey.rawRepresentation)) at \(url.path)")
        return k
    }
}

/// The paired viewers (host.json `pairedViewers`), cached in memory, persisted on change.
final class TrustStore: @unchecked Sendable {
    static let shared = TrustStore()
    private let lock = NSLock()
    private var viewers: [PairedViewer] = []

    func load(_ c: HostConfig) {
        lock.lock(); viewers = (c.pairedViewers ?? []).filter { $0.keyData != nil }; lock.unlock()
        HostStatus.shared.update { $0.pairedViewers = self.list }
    }

    var list: [PairedViewer] { lock.lock(); defer { lock.unlock() }; return viewers }

    func isPaired(_ key: Data) -> Bool { lock.lock(); defer { lock.unlock() }; return PairedViewers.contains(viewers, key: key) }

    func name(of key: Data) -> String? { lock.lock(); defer { lock.unlock() }; return viewers.first { $0.keyData == key }?.name }

    /// Pins `key`. host.json is written first: on failure this throws and nothing changes (in
    /// memory or on disk), so a pairing is never reported as done unless it survives a restart.
    func add(name: String, key: Data) throws {
        let now = Date()
        lock.lock()
        // Apply the change to the file as read now (not a snapshot), still under the lock, so
        // changes reach host.json in the order they were made and no other writer's change (a
        // display setting, an unpair from the CLI) is overwritten.
        do {
            try HostConfig.update { $0.pairedViewers = PairedViewers.adding($0.pairedViewers ?? [], name: name, key: key, at: now) }
        } catch {
            lock.unlock()
            throw error
        }
        viewers = PairedViewers.adding(viewers, name: name, key: key, at: now)
        let v = viewers
        lock.unlock()
        HostStatus.shared.update { $0.pairedViewers = v }
    }

    /// The viewers `q` names: full key hex, key prefix (≥ 8 hex chars), fingerprint prefix, or
    /// exact name. Case-insensitive for keys and fingerprints.
    static func matching(_ list: [PairedViewer], _ q: String) -> [PairedViewer] {
        let needle = q.lowercased().replacingOccurrences(of: " ", with: "")
        return list.filter { v in
            v.name == q || (needle.count >= 8 && (v.key.lowercased().hasPrefix(needle) || v.fingerprint.lowercased().replacingOccurrences(of: " ", with: "").hasPrefix(needle)))
        }
    }

    /// An unpair whose host.json write failed. Revocation fails closed: `removed` were still
    /// taken out of memory (they can't connect until the host restarts, and the caller ends
    /// their sessions), but the change isn't on disk, so it is reported as an error, never "removed".
    struct NotSaved: Error, CustomStringConvertible {
        let removed: [PairedViewer]
        let underlying: Error
        var description: String { "\(underlying)" }
    }

    /// Removes the viewers `q` names (`matching`) and returns them. host.json is written first;
    /// if that fails this throws `NotSaved` (the viewers are still removed from memory).
    @discardableResult
    func remove(matching q: String) throws -> [PairedViewer] {
        lock.lock()
        let gone = Self.matching(viewers, q)
        var failure: Error?
        if !gone.isEmpty {
            let keys = Set(gone.map { $0.key.lowercased() })
            do {
                try HostConfig.update { c in c.pairedViewers = (c.pairedViewers ?? []).filter { !keys.contains($0.key.lowercased()) } }
            } catch {
                failure = error
            }
        }
        viewers.removeAll { v in gone.contains(v) }
        let v = viewers
        lock.unlock()
        if !gone.isEmpty { HostStatus.shared.update { $0.pairedViewers = v } }
        if let failure { throw NotSaved(removed: gone, underlying: failure) }
        return gone
    }
}

/// One pairing waiting for the Mac user's answer.
struct PendingPairing {
    let sessionId: Int
    let viewerName: String
    let viewerFingerprint: String
    let address: String
    /// SAS, 6 digits.
    let code: UInt32
    let answer: (Bool) -> Void
}

/// The pairing window, the confirmation UI (menu-bar alert + control-socket CLI) and the rate
/// limiter. Thread-safe; UI work hops to the main queue.
final class PairingController: NSObject, @unchecked Sendable {
    static let shared = PairingController()
    let window = PairingWindow()
    let backoff = HandshakeBackoff()
    /// Called (main queue) when the window opens, so the dialer redials right away.
    var onOpen: (() -> Void)?
    /// Show the menu-bar alert (false for --selftest-ui / tests).
    var showAlerts = true
    /// Announces this Mac in the local network while the window is open (nil: never). Main queue only.
    var announcement: PairingAnnouncement?
    /// Org policy (ENTERPRISE.md §7, `allow_local_pairing`, `lan_mode`): may the window open?
    var pairingAllowed: () -> Bool = { true }
    static let pairingOffText = "Pairing new viewers is turned off by your organization"
    static let hostingOffText = "This computer isn't allowed to be controlled: turn on Glide → Settings → This Computer first"
    /// Why the window can't open now (shown and sent to `glide-host --pair`).
    var refusalText: () -> String = { PairingController.pairingOffText }

    private let lock = NSLock()
    private var pending: PendingPairing?
    /// The session pairing right now and how to stop it: closing the window stops it at once,
    /// even after the Mac user already answered (then there is no prompt left to withdraw).
    private var holder: (sessionId: Int, label: String, stop: () -> Void)?
    /// Main queue only: the alert on screen and the session it asks about.
    private var alert: NSAlert?
    private var alertSessionId: Int?
    /// Escape → Cancel while the alert is key (the Cancel button already has Return).
    private var keyMonitor: Any?
    private var expiry: DispatchWorkItem?
    /// `glide-host --pair` clients waiting for events (each client once, however often it sends
    /// `wait`).
    private let watchers = ControlWatchers()

    // MARK: Window

    func openWindow(source: String, duration: TimeInterval = PairingWindow.defaultDuration) {
        guard pairingAllowed() else {
            log("pairing: not opening the window (\(source)): turned off by the organization's policy")
            HostStatus.shared.note(refusalText(), warning: true)
            return
        }
        window.open(duration: duration)
        backoff.reset()
        let until = Date().addingTimeInterval(duration)
        HostStatus.shared.update { $0.pairingUntil = until; $0.note = nil }
        log("pairing: window open for \(Int(duration)) s (\(source))")
        let work = DispatchWorkItem { [weak self] in self?.windowExpired() }
        lock.lock(); expiry?.cancel(); expiry = work; lock.unlock()
        DispatchQueue.main.asyncAfter(deadline: .now() + duration + 0.2, execute: work)
        DispatchQueue.main.async { self.onOpen?(); self.announcement?.follow(self.window) }
    }

    func cancelWindow(source: String) {
        window.close()
        stopHolder()
        // A pairing still waiting for its confirmation ends with the window.
        lock.lock(); let p = pending; lock.unlock()
        if let p { answer(false, via: "pairing window cancelled", sessionId: p.sessionId) }
        HostStatus.shared.update { $0.pairingUntil = nil }
        log("pairing: window closed (\(source))")
        broadcast("done closed")
    }

    /// A second device asked to pair while one was pairing (the window already closed itself in
    /// `claim`). Stops the pairing in progress (AuthResult 2, not charged) and withdraws the prompt.
    func pairingContested(by name: String, address: String, fingerprint: String) {
        lock.lock(); let other = holder?.label ?? "another device"; lock.unlock()
        let asker = "“\(name)” (\(fingerprint)) at \(address)"
        cancelWindow(source: "\(asker) asked to pair while \(other) was pairing")
        // Name both: two legitimate devices asking at once (the user's second PC) look the same
        // as an attack, and the user can tell which one is theirs.
        HostStatus.shared.note("Two devices tried to pair at once, so pairing stopped: \(other) and \(asker). If you started only one, someone else tried too; if both are yours, pair them one at a time. Use Pair New Viewer… to try again.", warning: true)
    }

    /// A newer connection of the same viewer took session `sessionId`'s pairing slot
    /// (`PairingWindow.Claim.replaced`): withdraw its prompt and stop it (AuthResult 2, not
    /// charged). Its end is not reported to `--pair` watchers: the retry is about to prompt.
    /// (Which sessions were replaced is `window.wasReplaced`: one record, set atomically by the
    /// claim that replaced it, so no path here can see a half-applied replacement.)
    func replaced(sessionId: Int) {
        lock.lock()
        let wasPending = pending?.sessionId == sessionId
        if wasPending { pending = nil }
        let h = holder?.sessionId == sessionId ? holder : nil
        if h != nil { holder = nil }
        lock.unlock()
        if wasPending { DispatchQueue.main.async { self.closeAlert(sessionId: sessionId) } }
        h?.stop()
    }

    /// Session `sessionId` started pairing; `stop` ends it if the window closes first.
    /// Ignored for a session a retry already replaced (it can get here after the retry claimed
    /// the slot); that session stops itself (Session re-checks `window.holds`).
    func holding(sessionId: Int, label: String, stop: @escaping () -> Void) {
        lock.lock(); defer { lock.unlock() }
        guard !window.wasReplaced(sessionId) else { return }
        holder = (sessionId, label, stop)
    }

    private func stopHolder() {
        lock.lock(); let h = holder; holder = nil; lock.unlock()
        h?.stop()
    }

    private func windowExpired() {
        guard !window.isOpen() else { return }
        HostStatus.shared.update { $0.pairingUntil = nil }
        lock.lock(); let busy = pending != nil; lock.unlock()
        if !busy { log("pairing: window expired"); broadcast("done closed") }
    }

    // MARK: Confirmation

    /// A viewer is waiting: ask the Mac user (alert + CLI watchers). `answer` gets the first
    /// answer; `dismiss` cancels if the session ends first.
    func ask(_ p: PendingPairing) {
        lock.lock()
        // A replaced session must not take the retry's prompt (see `holding`).
        guard !window.wasReplaced(p.sessionId) else { lock.unlock(); return }
        pending = p
        lock.unlock()
        HostStatus.shared.update { $0.pairingWith = p.viewerName }
        broadcast("code \(String(format: "%06u", p.code)) \(p.viewerFingerprint.replacingOccurrences(of: " ", with: "")) \(p.viewerName)")
        guard showAlerts else { return }
        DispatchQueue.main.async {
            // Still the pending pairing? A retry (or an answer, or the session ending) may have
            // come in between: an older session's queued alert must not replace the retry's.
            self.lock.lock(); let current = self.pending?.sessionId == p.sessionId; self.lock.unlock()
            guard current else { return }
            self.showAlert(p)
        }
    }

    /// Answer the pending pairing for `sessionId` (if still pending). Returns false if none.
    @discardableResult
    func answer(_ ok: Bool, via: String, sessionId: Int? = nil) -> Bool {
        lock.lock()
        guard let p = pending, sessionId == nil || sessionId == p.sessionId else { lock.unlock(); return false }
        pending = nil
        lock.unlock()
        log("pairing: Mac user \(ok ? "confirmed" : "declined") the code for “\(p.viewerName)” (\(via))")
        DispatchQueue.main.async { self.closeAlert(sessionId: p.sessionId) }
        p.answer(ok)
        return true
    }

    /// `glide-host --pair-code NNNNNN`: confirm iff the code matches (a typed code is compared by
    /// the machine, so the user can't just click through).
    func answer(code: String) -> String {
        let digits = code.filter(\.isNumber)
        lock.lock(); let p = pending; lock.unlock()
        guard let p else { return "error no viewer is waiting to pair (open the window with glide-host --pair, then connect the viewer)" }
        let ok = digits.count == 6 && UInt32(digits) == p.code
        answer(ok, via: "typed code", sessionId: p.sessionId)
        return ok ? "ok confirmed — waiting for the other device to confirm too" : "error code mismatch — pairing declined (the other device may be talking to someone else)"
    }

    /// The session ended or the viewer answered no / timed out: withdraw the question.
    func finished(sessionId: Int, result: String) {
        lock.lock()
        let was = pending?.sessionId == sessionId
        if was { pending = nil }
        if holder?.sessionId == sessionId { holder = nil }
        let quiet = window.wasReplaced(sessionId)
        lock.unlock()
        if was { DispatchQueue.main.async { self.closeAlert(sessionId: sessionId) } }
        if quiet { return }  // replaced by a retry of the same viewer: that one reports
        HostStatus.shared.update { $0.pairingWith = nil }
        broadcast("done \(result)")
        if !window.isOpen() { HostStatus.shared.update { $0.pairingUntil = nil } }
    }

    var pendingCode: UInt32? { lock.lock(); defer { lock.unlock() }; return pending?.code }

    // MARK: Alert (menu-bar app; non-modal so the host keeps running)
    //
    // Any LAN peer can raise this alert while the pairing window is open, so it must never be
    // confirmed by accident (THREAT_MODEL.md): it floats above other windows but doesn't activate
    // the app or take key focus, so keystrokes meant for another app never reach it; Return and
    // Escape mean Cancel once it is focused; and the confirm button only works after it has been
    // on screen for `confirmDelay`, so a click already on its way lands on nothing.

    static let cancelIndex = 0, confirmIndex = 1
    /// Seconds the confirm button stays disabled after the alert appears.
    static let confirmDelay: TimeInterval = 1

    /// Builds the alert (also used by --selftest-ui): buttons[cancelIndex] = Cancel (the default:
    /// Return, focus ring), buttons[confirmIndex] = "Codes Match — Pair" (no key equivalent,
    /// disabled until `showAlert` arms it).
    static func makeAlert(name: String, fingerprint: String, address: String, code: UInt32) -> NSAlert {
        let a = NSAlert()
        a.alertStyle = .warning
        // The viewer chose its own name: it goes in a field of its own, never in the title or the
        // instructions, so it can't pose as an instruction (THREAT_MODEL.md).
        a.messageText = "A device at \(address) asks to control this Mac"
        a.informativeText = "If you started pairing on that device, continue only if it shows exactly the same code. Confirm there as well.\n\nIts name: \(name)\nViewer key: \(fingerprint)\n\nIf it shows a different code or none at all, click Cancel: another device on the network may be trying to pair, or intercepting the connection."
        a.accessoryView = codeLabel(GlideHandshake.sasText(code))
        let cancel = a.addButton(withTitle: "Cancel")
        let confirm = a.addButton(withTitle: "Codes Match — Pair")
        cancel.keyEquivalent = "\r"
        confirm.keyEquivalent = ""
        confirm.isEnabled = false
        a.window.initialFirstResponder = cancel
        return a
    }

    /// The code as large in the viewer's question as in the host's: people compare the two.
    static func codeLabel(_ code: String) -> NSTextField {
        let label = NSTextField(labelWithString: code)
        label.font = .monospacedDigitSystemFont(ofSize: 36, weight: .semibold)
        label.alignment = .center
        label.frame = NSRect(x: 0, y: 0, width: 260, height: 48)
        return label
    }

    private func showAlert(_ p: PendingPairing) {
        closeAlert(sessionId: nil)
        let a = Self.makeAlert(name: p.viewerName, fingerprint: p.viewerFingerprint, address: p.address, code: p.code)
        let cancel = a.buttons[Self.cancelIndex], confirm = a.buttons[Self.confirmIndex]
        cancel.target = self; cancel.action = #selector(cancelClicked); cancel.tag = p.sessionId
        confirm.target = self; confirm.action = #selector(matchClicked); confirm.tag = p.sessionId
        a.layout()
        let w = a.window
        w.level = .floating
        w.collectionBehavior.formUnion([.canJoinAllSpaces, .fullScreenAuxiliary])
        (w as? NSPanel)?.hidesOnDeactivate = false
        w.center()
        // Shown, not focused: no NSApp.activate, no makeKey. The user clicks it to answer.
        w.orderFrontRegardless()
        alert = a
        alertSessionId = p.sessionId
        keyMonitor = NSEvent.addLocalMonitorForEvents(matching: .keyDown) { [weak self, weak w] e in
            guard let w, e.window === w, e.keyCode == 53 /* Escape */ else { return e }
            self?.answer(false, via: "menu-bar alert (Escape)", sessionId: p.sessionId)
            return nil
        }
        DispatchQueue.main.asyncAfter(deadline: .now() + Self.confirmDelay) { [weak self, weak a] in
            guard let self, let a, self.alert === a else { return }
            a.buttons[Self.confirmIndex].isEnabled = true
        }
    }

    /// Closes the alert if it asks about `sessionId` (nil: whichever is shown). Main queue. A
    /// session that ended or was answered never closes a newer session's alert.
    private func closeAlert(sessionId: Int?) {
        guard alert != nil, sessionId == nil || sessionId == alertSessionId else { return }
        if let m = keyMonitor { NSEvent.removeMonitor(m); keyMonitor = nil }
        alert?.window.orderOut(nil)
        alert = nil
        alertSessionId = nil
    }

    @objc private func matchClicked(_ b: NSButton) { answer(true, via: "menu-bar alert", sessionId: b.tag) }
    @objc private func cancelClicked(_ b: NSButton) { answer(false, via: "menu-bar alert", sessionId: b.tag) }

    // MARK: Control socket (glide-host --pair / --pair-code / --paired / --unpair)

    /// `control.sock` in the config folder ($GLIDE_HOST_CONTROL_SOCKET overrides, e.g. for a test
    /// instance whose config folder path is too long for a socket address).
    static var socketPath: String {
        if let p = ProcessInfo.processInfo.environment["GLIDE_HOST_CONTROL_SOCKET"], !p.isEmpty { return p }
        return HostConfig.dir.appendingPathComponent("control.sock").path
    }
    private var server: ControlServer?

    func startControlSocket() {
        startControlSocket(ControlServer(path: Self.socketPath) { [weak self] line, client in self?.control(line, client) }, attempt: 0)
    }

    /// A Glide that hands over to this one removes its socket first and holds the lock until it has
    /// quit (HostShutdown, up to 10 s later). So this one tries again: without its socket, installers,
    /// updates and another copy of Glide would take it for not running.
    private func startControlSocket(_ s: ControlServer, attempt: Int) {
        guard !HostShutdown.done else { return }  // both on the main thread
        do { try s.start(); server = s; log("control: listening on \(Self.socketPath)") }
        catch ControlError.inUse(let path) {
            if attempt == 0 { log("control: not available yet: \(ControlError.inUse(path)); trying again") }
            DispatchQueue.main.asyncAfter(deadline: .now() + (attempt < 60 ? 0.25 : 5)) { [weak self] in
                self?.startControlSocket(s, attempt: attempt + 1)
            }
        }
        catch { log("control: not available: \(error)") }
    }

    private func broadcast(_ line: String) { watchers.broadcast(line) }

    private func control(_ line: String, _ c: ControlClientRef) {
        let parts = line.split(separator: " ", maxSplits: 1).map(String.init)
        switch parts.first ?? "" {
        case "open":
            guard pairingAllowed() else { c.send("error \(refusalText().lowercased())"); return }
            openWindow(source: "glide-host --pair")
            c.send("ok open \(Int(PairingWindow.defaultDuration))")
        case "wait":
            lock.lock(); watchers.add(c); let p = pending; lock.unlock()
            if let p { c.send("code \(String(format: "%06u", p.code)) \(p.viewerFingerprint.replacingOccurrences(of: " ", with: "")) \(p.viewerName)") }
        case "code":
            c.send(answer(code: parts.count > 1 ? parts[1] : ""))
        case "cancel":
            cancelWindow(source: "glide-host CLI")
            c.send("ok closed")
        case "list":
            for v in TrustStore.shared.list { c.send("viewer \(v.key) \(v.paired) \(v.name)") }
            c.send("end")
        case "unpair":
            let gone: [PairedViewer]
            do { gone = try TrustStore.shared.remove(matching: parts.count > 1 ? parts[1] : "") } catch {
                let removed = (error as? TrustStore.NotSaved)?.removed ?? []
                log("pairing: unpair via CLI not saved: \(error); \(removed.count) viewer(s) refused until the host restarts")
                if !removed.isEmpty { DispatchQueue.main.async { self.onRemove?(removed) } }
                c.send("error couldn't save host.json (\(error)): the viewer is disconnected and refused until Glide Host restarts, then paired again. Fix the file or move it away, then unpair again.")
                return
            }
            if gone.isEmpty { c.send("error no paired viewer matches") }
            else {
                for v in gone { log("pairing: removed viewer “\(v.name)” (\(v.fingerprint)) via CLI") }
                DispatchQueue.main.async { self.onRemove?(gone) }
                c.send("ok removed \(gone.map(\.name).joined(separator: ", "))")
            }
        case "identity":
            c.send("identity \(HostStatus.shared.snapshot.hostFingerprint ?? "?")")
        default:
            // Instance coordination (Instance.swift): instance / show-setup / handoff / quit.
            if let reply = instanceCommand?(line) { c.send(reply) } else { c.send("error unknown command") }
        }
    }

    /// Handles the instance commands; nil = unknown.
    var instanceCommand: ((String) -> String?)?

    /// Called (main queue) after viewers were removed, so their sessions can be ended.
    var onRemove: (([PairedViewer]) -> Void)?
}
