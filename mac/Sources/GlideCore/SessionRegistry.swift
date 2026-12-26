import Foundation

/// Tracks the active session and connections still authenticating. A new connection never affects
/// the active session until it authenticates (so an unauthenticated peer can't kick the viewer).
///
/// A managed (Glide Cloud) session is never replaced and never replaces (ENTERPRISE.md §6.7
/// "busy"): the host reserves the slot when it accepts the offer (`reserveManaged`, refused while
/// any session is active), and until `releaseManaged` a LAN viewer that authenticates is refused
/// instead of replacing anything.
///
/// Connections that are only for files (PROTOCOL.md §15.1) have places of their own beside the active session: one
/// for each viewer and `maxFiles` in all.
public final class SessionRegistry<S: AnyObject>: @unchecked Sendable {
    public let maxPending: Int
    public let maxPendingPerSource: Int
    private let lock = NSLock()
    /// `door`: it is only for files, and waits for an earlier one of the same viewer to leave.
    private var pending: [(s: S, source: String, protected: Bool, door: (viewer: Data, id: Int)?)] = []
    public var current: S? { lock.lock(); defer { lock.unlock() }; return _current }
    private var _current: S?
    /// `_current` is a managed session.
    private var currentManaged = false
    /// A managed session was accepted and owns the slot until `releaseManaged`.
    private var reserved = false
    public static var maxFiles: Int { 4 }
    private var files: [(s: S, id: Int, viewer: Data)] = []
    /// Whether a connection for files copies some now. Asked under the lock, so it has to answer without waiting for
    /// anything. Set once, before anything connects.
    public var isMoving: (S) -> Bool = { _ in false }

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
        pending.append((s, source, protected, nil))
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

    public enum FilesPlace {
        case entered
        /// The caller ends this one, an earlier one of the same viewer, and asks again when it has ended.
        case after(S)
        /// There are too many, a newer one of the same viewer is there, or a managed session has this computer.
        case refused
    }

    /// `s` authenticated and is only for files. It affects no other viewer's session. Ignored (refused) if it isn't
    /// pending. `id` counts up with each connection.
    public func enterFiles(_ s: S, id: Int, viewer: Data) -> FilesPlace {
        lock.lock(); defer { lock.unlock() }
        guard let i = pending.firstIndex(where: { $0.s === s }) else { return .refused }
        let newer = files.contains { $0.viewer == viewer && $0.id > id } || pending.contains { $0.door.map { $0.viewer == viewer && $0.id > id } ?? false }
        if managedBusyLocked || newer { pending.remove(at: i); return .refused }
        if let old = files.first(where: { $0.viewer == viewer }) {
            // One of each viewer waits, the newest. An earlier one hears that when it asks again, and has no right to its
            // room until then.
            for j in pending.indices where pending[j].door?.viewer == viewer { pending[j].protected = false }
            pending[i].door = (viewer, id)
            pending[i].protected = true  // nothing pushes it out
            return .after(old.s)
        }
        pending.remove(at: i)
        guard files.count < Self.maxFiles else { return .refused }
        files.append((s, id, viewer))
        return .entered
    }

    /// The connections that are only for files.
    public var filesOpen: [S] { lock.lock(); defer { lock.unlock() }; return files.map(\.s) }

    /// Files are copied on one of them: a managed session is answered busy.
    public var filesMoving: Bool { filesOpen.contains(where: isMoving) }

    /// Who uses this computer now: the screen, and whether files are copied without it (`HostInstance.LiveSessions`).
    public var use: (screen: HostInstance.HostSession, files: Bool) {
        lock.lock(); defer { lock.unlock() }
        return (managedBusyLocked ? .cloud : _current != nil ? .direct : .none, files.contains { isMoving($0.s) })
    }

    /// The host accepted a managed session: reserve the slot. False while a session is active,
    /// another managed session holds the reservation, or files are copied without the screen. The caller ends the
    /// `filesOpen`.
    public func reserveManaged() -> Bool {
        lock.lock(); defer { lock.unlock() }
        guard _current == nil, !reserved, !files.contains(where: { isMoving($0.s) }) else { return false }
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
        files.removeAll { $0.s === s }
        if _current === s { _current = nil; currentManaged = false; return true }
        return false
    }

    /// Everything (active, pending and only for files), e.g. to end all on pause.
    public var all: [S] {
        lock.lock(); defer { lock.unlock() }
        return (_current.map { [$0] } ?? []) + files.map(\.s) + pending.map(\.s)
    }
}
