import Foundation
import GlideCore

/// The viewer's latest local Tailscale status (docs/TAILSCALE.md), shared by the Connections
/// window and sessions. Probing runs the CLI (up to 2.5 s), so it only ever happens on a
/// background queue; callers read the last snapshot. Nothing is probed while the
/// organization's policy turns LAN mode off: a tailnet connection is a direct connection too.
final class TailscaleCache: @unchecked Sendable {
    static let shared = TailscaleCache()

    private let lock = NSLock()
    private var status: TailscaleStatus?
    private var probedAt = Date.distantPast
    private var probing = false
    private var waiting: [(TailscaleStatus?) -> Void] = []

    /// The last snapshot (nil: not installed, not running, LAN mode off, or not probed yet).
    var current: TailscaleStatus? {
        lock.lock(); defer { lock.unlock() }
        return status
    }

    /// Re-probes in the background when the snapshot is older than `maxAge`, then calls `then`
    /// on the main queue with the (possibly unchanged) snapshot.
    func refresh(maxAge: TimeInterval = 30, then: ((TailscaleStatus?) -> Void)? = nil) {
        guard ManagedViewer.shared.lanBlockedReason == nil else {
            lock.lock(); status = nil; lock.unlock()
            if let then { DispatchQueue.main.async { then(nil) } }
            return
        }
        lock.lock()
        if let then { waiting.append(then) }
        let fresh = Date().timeIntervalSince(probedAt) < maxAge
        if fresh || probing {
            let callbacks = probing ? [] : waiting
            if !probing { waiting = [] }
            let st = status
            lock.unlock()
            if !callbacks.isEmpty { DispatchQueue.main.async { callbacks.forEach { $0(st) } } }
            return
        }
        probing = true
        lock.unlock()
        DispatchQueue.global(qos: .utility).async {
            let st = Tailscale.probe().status
            self.lock.lock()
            self.status = st
            self.probedAt = Date()
            self.probing = false
            let callbacks = self.waiting
            self.waiting = []
            self.lock.unlock()
            DispatchQueue.main.async { callbacks.forEach { $0(st) } }
        }
    }
}
