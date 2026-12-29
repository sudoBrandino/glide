import AppKit
import GlideCore

/// `KeyboardTurns` for all sessions, with the clock and the clicks that it needs. It isn't part of a session: the wait goes
/// on when a connection ends. Main thread only.
final class SessionTurns {
    static let shared = SessionTurns()
    private static let screens = ProtectedScreens()
    /// A protected screen is up in one of the sessions. Any thread.
    static var isAnyProtected: Bool { screens.isAny }

    private let turns = KeyboardTurns<ObjectIdentifier>()
    private var timer: Timer?
    private var monitor: Any?
    private var last: TimeInterval = 0

    func isFree(for s: ViewerSession) -> Bool { turns.isFree(for: ObjectIdentifier(s)) }

    func ask(_ s: ViewerSession, _ what: String, _ work: @escaping () -> Void) { turns.ask(ObjectIdentifier(s), what, work) }

    func set(_ s: ViewerSession, shown: Bool, holds: Bool, keys: Bool?) {
        set(id: ObjectIdentifier(s), shown: shown, holds: holds, keys: keys)
    }

    func set(id: ObjectIdentifier, shown: Bool, holds: Bool, keys: Bool?) {
        turns.set(id, shown: shown, holds: holds, keys: keys, now: SecureSession.now)
        watch()
    }

    func forget(_ s: ViewerSession) {
        forget(id: ObjectIdentifier(s))
    }

    func forget(id: ObjectIdentifier) {
        turns.forget(id, now: SecureSession.now)
        watch()
    }

    /// Only while somebody may still be typing.
    private func watch() {
        Self.screens.follow({ turns.isAnyProtected }, look: ClipboardSync.lookAll)
        guard turns.isPausing != (timer != nil) else { return }
        guard turns.isPausing else {
            timer?.invalidate()
            timer = nil
            if let monitor { NSEvent.removeMonitor(monitor) }
            monitor = nil
            return
        }
        last = SecureSession.now
        let t = Timer(timeInterval: 0.1, repeats: true) { [weak self] _ in self?.look() }
        RunLoop.main.add(t, forMode: .common)
        timer = t
        // Clicks in Glide's own windows, and none that go to another program.
        monitor = NSEvent.addLocalMonitorForEvents(matching: [.leftMouseDown, .rightMouseDown]) { [weak self] e in
            let at = e.timestamp
            // After the window has got the click: what comes up now mustn't get it.
            DispatchQueue.main.async {
                self?.turns.clicked(at: at)
                self?.watch()
            }
            return e
        }
    }

    private func look() {
        let now = SecureSession.now
        turns.look(now, typed: SecureSession.keyIsDown(since: last, now))
        last = now
        watch()
    }
}
