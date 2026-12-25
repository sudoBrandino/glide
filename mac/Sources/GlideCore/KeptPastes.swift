import Foundation

/// Where files copied on a viewer's computer are pasted on this Mac (`PasteHere`), from one connection of the same viewer
/// to the next (PROTOCOL.md §6.9). In memory only. The lists in it end by themselves (`FilePaste`); this sees to the
/// folder they are in.
///
/// A viewer is often back before this Mac has noticed that its last connection is gone. So the new session takes what
/// it needs also from one that still ends, and that one has nothing to put away then.
public final class KeptPastes<P: AnyObject>: @unchecked Sendable {
    private struct Entry {
        let who: FilePeer, what: P
        /// The session that uses it. nil: it waits, `until` then.
        var by: ObjectIdentifier?
        var until: TimeInterval = 0
        /// Nothing of it may go on after that session.
        var last = false
    }

    /// Most viewers whose pastes wait.
    static var most: Int { 4 }
    private let keepFor: TimeInterval
    private let end: (P) -> Void
    private let lock = NSLock()
    private var entries: [Entry] = []

    /// `end`: nobody comes back for it. Called on any thread.
    public init(keepFor: TimeInterval = 120, end: @escaping (P) -> Void) { self.keepFor = keepFor; self.end = end }

    /// For a new session of `who`: what an earlier one has or left, or else a new one.
    public func take(_ who: FilePeer, by session: AnyObject, _ make: () -> P) -> P {
        lock.withLock {
            if let i = entries.firstIndex(where: { $0.who == who && !$0.last }) {
                entries[i].by = ObjectIdentifier(session)
                return entries[i].what
            }
            let p = make()
            entries.append(Entry(who: who, what: p, by: ObjectIdentifier(session)))
            return p
        }
    }

    /// The session is over. `keep`: the next one may go on with it. False: the next one has it already.
    @discardableResult
    public func leave(_ what: P, by session: AnyObject, keep: Bool) -> Bool {
        let over: [P]? = lock.withLock {
            guard let i = entries.firstIndex(where: { $0.what === what && $0.by == ObjectIdentifier(session) }) else { return nil }
            guard keep, !entries[i].last else { return [entries.remove(at: i).what] }
            var e = entries.remove(at: i)
            e.by = nil; e.until = FilePaste.now() + keepFor
            entries.append(e)
            DispatchQueue.global().asyncAfter(deadline: .now() + keepFor + 0.01) { [weak self] in self?.expire() }
            guard entries.filter({ $0.by == nil }).count > Self.most, let old = entries.firstIndex(where: { $0.by == nil }) else { return [] }
            return [entries.remove(at: old).what]
        }
        over?.forEach(end)
        return over != nil
    }

    /// Nothing goes on: for `who`, or for anybody. Not what a session has now either, once that is over.
    public func forget(_ who: FilePeer? = nil) {
        lock.withLock { for i in entries.indices where who == nil || entries[i].who == who { entries[i].last = true } }
        remove { $0.by == nil && $0.last }
    }

    private func expire() { let now = FilePaste.now(); remove { $0.by == nil && $0.until <= now } }

    private func remove(_ which: (Entry) -> Bool) {
        let over = lock.withLock { () -> [P] in
            defer { entries.removeAll(where: which) }
            return entries.filter(which).map(\.what)
        }
        over.forEach(end)
    }
}
