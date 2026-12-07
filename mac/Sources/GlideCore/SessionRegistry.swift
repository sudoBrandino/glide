import Foundation

/// Tracks the active session and connections still authenticating. A new connection never affects
/// the active session until it authenticates (so an unauthenticated peer can't kick the viewer).
///
/// A managed (Glide Cloud) session is never replaced and never replaces (ENTERPRISE.md §6.7
/// "busy"): the host reserves the slot when it accepts the offer (`reserveManaged`, refused while
/// any session is active), and until `releaseManaged` a LAN viewer that authenticates is refused
/// instead of replacing anything.
public final class SessionRegistry<S: AnyObject>: @unchecked Sendable {
    public let maxPending: Int
    public let maxPendingPerSource: Int
    private let lock = NSLock()
    private var pending: [(s: S, source: String, protected: Bool)] = []
    public var current: S? { lock.lock(); defer { lock.unlock() }; return _current }
    private var _current: S?
    /// `_current` is a managed session.
    private var currentManaged = false
    /// A managed session was accepted and owns the slot until `releaseManaged`.
    private var reserved = false

    public init(maxPending: Int = 4, maxPendingPerSource: Int = 2) {
        self.maxPending = maxPending
        self.maxPendingPerSource = maxPendingPerSource
    }

    public var pendingCount: Int { lock.lock(); defer { lock.unlock() }; return pending.count }

    /// Registers a new, unauthenticated connection from `source` (a rate-limit bucket: the peer's
    /// IPv4 address or IPv6 /64, so rotating addresses doesn't buy more slots). When a limit is hit
    /// it evicts the oldest *unprotected* pending connection — from the same source if that source
    /// is at its per-source limit, otherwise the oldest overall — so a peer holding junk
    /// connections can't lock out a legitimate login. Protected connections (a pairing in progress,
    /// see `protect`, and `protected` ones such as outbound or relay sessions) are never evicted.
    /// A connection that may not evict (`mayEvict` false: its source is rate-limited) or that finds
    /// nothing evictable is refused instead.
    ///
    /// Returns the session the caller must end: the evicted one, `s` itself when refused, or nil.
    @discardableResult
    public func admit(_ s: S, source: String, mayEvict: Bool = true, protected: Bool = false) -> S? {
        lock.lock(); defer { lock.unlock() }
        let sourceFull = pending.filter({ $0.source == source }).count >= maxPendingPerSource
        let full = pending.count >= maxPending
        var evicted: S?
        if sourceFull || full {
            let victim = sourceFull ? pending.firstIndex { $0.source == source && !$0.protected }
                                    : pending.firstIndex { !$0.protected }
            guard mayEvict || protected, let i = victim else { return s }
            evicted = pending.remove(at: i).s
        }
        pending.append((s, source, protected))
        return evicted
    }

    /// `s` started pairing: it can no longer be evicted (a pairing waits up to a minute for both
    /// users, so it would otherwise always be the oldest pending connection).
    public func protect(_ s: S) {
        lock.lock(); defer { lock.unlock() }
        if let i = pending.firstIndex(where: { $0.s === s }) { pending[i].protected = true }
    }

    /// `s` authenticated: it becomes the active session. Returns the session it replaces (the
    /// caller ends it), or nil. Ignored (returns nil, no change) if `s` isn't pending. A LAN
    /// session (`managed: false`) replaces a LAN session but is refused (`refused`, not promoted;
    /// the caller ends it) while a managed session is active or reserved; a managed session is
    /// refused while any session is active.
    @discardableResult
    public func authenticated(_ s: S, managed: Bool = false) -> (promoted: Bool, replaced: S?, refused: Bool) {
        lock.lock(); defer { lock.unlock() }
        guard let i = pending.firstIndex(where: { $0.s === s }) else { return (false, nil, false) }
        if managed ? (_current != nil && _current !== s) : managedBusyLocked {
            pending.remove(at: i)
            return (false, nil, true)
        }
        pending.remove(at: i)
        let old = _current
        _current = s
        currentManaged = managed
        return (true, old === s ? nil : old, false)
    }

    /// The host accepted a managed session: reserve the slot. False while a session is active or
    /// another managed session holds the reservation.
    public func reserveManaged() -> Bool {
        lock.lock(); defer { lock.unlock() }
        guard _current == nil, !reserved else { return false }
        reserved = true
        return true
    }

    /// The managed session is over (or never started).
    public func releaseManaged() {
        lock.lock(); reserved = false; lock.unlock()
    }

    /// A managed session is active or reserved: LAN viewers are answered busy.
    public var managedBusy: Bool { lock.lock(); defer { lock.unlock() }; return managedBusyLocked }

    private var managedBusyLocked: Bool { reserved || (_current != nil && currentManaged) }

    /// `s` ended (pending or active). Returns true if it was the active session.
    @discardableResult
    public func ended(_ s: S) -> Bool {
        lock.lock(); defer { lock.unlock() }
        pending.removeAll { $0.s === s }
        if _current === s { _current = nil; currentManaged = false; return true }
        return false
    }

    /// Everything (active + pending), e.g. to end all on pause.
    public var all: [S] {
        lock.lock(); defer { lock.unlock() }
        return (_current.map { [$0] } ?? []) + pending.map(\.s)
    }
}
