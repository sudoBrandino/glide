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
    private var pending: [(s: S, source: String)] = []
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

    /// Registers a new, unauthenticated connection from `source` (peer IP). Never refuses: when a
    /// limit is hit it evicts the oldest pending connection — from the same source if that source is
    /// at its per-source limit, otherwise the oldest overall — so a peer holding junk connections
    /// can't lock out a legitimate login. Returns the evicted session (the caller ends it), if any.
    @discardableResult
    public func admit(_ s: S, source: String) -> S? {
        lock.lock(); defer { lock.unlock() }
        var evicted: S?
        if pending.filter({ $0.source == source }).count >= maxPendingPerSource,
           let i = pending.firstIndex(where: { $0.source == source }) {
            evicted = pending.remove(at: i).s
        } else if pending.count >= maxPending {
            evicted = pending.removeFirst().s
        }
        pending.append((s, source))
        return evicted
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
