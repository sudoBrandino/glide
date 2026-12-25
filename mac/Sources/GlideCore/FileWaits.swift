import Foundation

/// Looks at folders that macOS may ask the person here about. Such a look returns once they have answered, which can be
/// never, and nothing can end it. So each other computer has one of a kind at a time, however many connections it makes.
final class FileWaits: @unchecked Sendable {
    enum Kind: Hashable {
        /// The questions of the file window.
        case look
        /// Reading what is about to be sent.
        case read
        /// Opening the folder that files go into.
        case open
    }

    private struct Key: Hashable { var who: Data, kind: Kind }

    private let lock = NSLock()
    /// What runs, and who wants to know when it has returned.
    private var running: [Key: [ObjectIdentifier: () -> Void]] = [:]

    /// nil: one of this kind still runs. `again` is called once when that has returned, on any queue. Else the caller
    /// calls the answer when its own has returned. Nobody waits for another here.
    func enter(_ kind: Kind, _ who: FilePeer?, by caller: AnyObject? = nil, again: (() -> Void)? = nil) -> (() -> Void)? {
        guard let who else { return {} }
        let key = Key(who: who.key, kind: kind)
        let free = lock.withLock { () -> Bool in
            if running[key] == nil { running[key] = [:]; return true }
            if let caller, let again { running[key]?[ObjectIdentifier(caller)] = again }
            return false
        }
        guard free else { return nil }
        return { [self] in
            let next = lock.withLock { running.removeValue(forKey: key) } ?? [:]
            next.values.forEach { $0() }
        }
    }

    /// `caller` is over.
    func forget(_ caller: AnyObject) {
        lock.withLock { for k in running.keys { running[k]?[ObjectIdentifier(caller)] = nil } }
    }
}
