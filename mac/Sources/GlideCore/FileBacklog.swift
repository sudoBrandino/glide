import Foundation

/// Counts the messages of the other computer that wait for a queue here, which a slow disk can hold up. Every message
/// counts, because many small ones take memory too, not only file data.
final class FileBacklog: @unchecked Sendable {
    /// Most messages that wait. A computer that keeps to the protocol never gets there, however slow this one is: for each
    /// file of a transfer there are its data and its end, or an acknowledgement of each.
    let most: Int
    private let lock = NSLock()
    private var count = 0, bytes: UInt64 = 0

    /// `transfers`: how many can run at once.
    init(_ limits: FileLimits, transfers: Int) { most = max(0, min(limits.maxFiles, 1 << 24)) * 2 * transfers + 1000 }

    /// False: it's too much, and `m` can't wait.
    func enter(_ m: FileMessage) -> Bool { enter(bytes: m.waitingBytes) }
    func leave(_ m: FileMessage) { leave(bytes: m.waitingBytes) }

    func enter(bytes n: UInt64) -> Bool {
        lock.withLock {
            guard count < most, bytes + n <= FileMessage.receiveQueueMax else { return false }
            count += 1; bytes += n
            return true
        }
    }

    func leave(bytes n: UInt64) { lock.withLock { count -= 1; bytes -= n } }

    /// How many wait now.
    var waiting: Int { lock.withLock { count } }
}

extension FileMessage {
    /// What it takes besides its numbers. (Of offers, whose lists are long, only `maxPendingOffers` wait.)
    fileprivate var waitingBytes: UInt64 {
        switch self {
        case let .chunk(_, _, _, d): return UInt64(d.count)
        case let .answer(_, _, s), let .cancel(_, _, s), let .pullResult(_, s), let .resumeAt(_, _, s, _, _): return UInt64(s.utf8.count)
        default: return 0
        }
    }
}
