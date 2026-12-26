import CryptoKit
import Foundation

/// Whose transfer it is (PROTOCOL.md §6.9): the other side's pinned key, and in a managed session also
/// the user.
public struct FilePeer: Hashable, Sendable {
    public var key: Data
    public var user: String?
    public init(key: Data, user: String? = nil) { self.key = key; self.user = user }
}

extension FileMessage {
    /// What names a transfer after a lost connection: the SHA-256 of its `FileOffer` message. This goes through the whole
    /// list, so a transfer keeps it (`OfferHash`).
    var fingerprint: Data { Data(SHA256.hash(data: encoded)) }
}

/// The `fingerprint` of one offer: made when it is first needed, and then kept. The list can have thousands of files, and
/// each message about a kept transfer compares it.
struct OfferHash {
    private var value: Data?
    /// How often it was made, for tests.
    private(set) var made = 0

    mutating func of(_ offer: @autoclosure () -> FileMessage) -> Data {
        if let value { return value }
        let v = offer().fingerprint
        value = v
        made += 1
        return v
    }
}

/// Transfers that a lost connection cut short, until the other computer is back (PROTOCOL.md §6.9). In
/// memory only: at most one in each direction for each other side, for at most `keepFor`. Shared by all
/// sessions of this Mac as a host, one after the other; a session window has its own.
public final class KeptTransfers: @unchecked Sendable {
    public static let keepFor: TimeInterval = 30 * 60
    /// What a transfer that didn't go on says.
    static let lost = "File transfer interrupted: connection lost"

    struct Out {
        var who: FilePeer
        var og: FileOutgoing
        /// `og.fingerprint`: known before the lock is taken.
        let offer: Data
        /// These files were copied here, so a locked Mac keeps them (`FileTransferEngine.withheldCopied`).
        var copied: Bool
        var until: TimeInterval
        init(who: FilePeer, og: FileOutgoing, copied: Bool, until: TimeInterval) {
            self.who = who; self.og = og; self.copied = copied; self.until = until
            offer = og.fingerprint
        }
    }

    struct In {
        var who: FilePeer
        var inc: FileIncoming
        /// `inc.fingerprint`, likewise.
        let offer: Data
        var until: TimeInterval
        init(who: FilePeer, inc: FileIncoming, until: TimeInterval) {
            self.who = who; self.inc = inc; self.until = until
            offer = inc.fingerprint
        }
    }

    /// Items the viewer hasn't offered yet, or whose offer wasn't answered.
    private struct Waiting {
        var who: FilePeer
        var items: [FileItems]
        var until: TimeInterval
    }

    /// A transfer that arrived completely; the sender may not know yet.
    private struct Finished {
        var who: FilePeer
        var id: UInt32
        var offer: Data
        var files: Int
        var until: TimeInterval
    }

    /// A kept transfer is over, because it waited too long or the other side can't go on. Called on any
    /// queue; set it before the first session.
    public var onOver: (_ incoming: Bool) -> Void = { _ in }

    /// Shared by all connections that could make the person here wait for the same question.
    let asks: FileWaits
    private let keepFor: TimeInterval
    private let lock = NSLock()
    private var out: [Out] = [], inc: [In] = [], waiting: [Waiting] = [], finished: [Finished] = []
    private static let finishedMax = 16
    private var lastId: UInt32 = 0
    private var epochValue = 0
    /// Engines that haven't stopped yet: what runs in them isn't kept yet.
    private var live: [FilePeer: Int] = [:]
    private let queue = DispatchQueue(label: "glide.files.kept", qos: .utility)
    private var scheduled = false

    public init(keepFor: TimeInterval = KeptTransfers.keepFor) { self.keepFor = keepFor; asks = FileWaits() }

    /// Transfers of its own, for the same computers as `other`.
    public init(beside other: KeptTransfers) { keepFor = other.keepFor; asks = other.asks }

    /// Goes on while the Mac sleeps, whatever happens to the clock on the wall.
    static func now() -> TimeInterval {
        var t = timespec()
        clock_gettime(CLOCK_MONOTONIC, &t)
        return TimeInterval(t.tv_sec) + TimeInterval(t.tv_nsec) / 1e9
    }

    var deadline: TimeInterval { Self.now() + keepFor }
    /// Changes when something ends on purpose: what an engine wants to keep from before is too late then.
    var epoch: Int { lock.withLock { epochValue } }

    /// A number for the next transfer from here, without bits 31 and 30 (§6.7). Never one that is kept.
    func nextId() -> UInt32 {
        lock.withLock {
            lastId = lastId >= FileMessage.hostFetchIdBit - 1 ? 1 : lastId + 1
            return lastId
        }
    }

    func entered(_ who: FilePeer) { lock.withLock { live[who, default: 0] += 1 } }
    func left(_ who: FilePeer) { lock.withLock { live[who] = live[who].flatMap { $0 > 1 ? $0 - 1 : nil } } }
    /// An earlier connection to `who` is still being put away.
    func others(_ who: FilePeer) -> Bool { lock.withLock { live[who, default: 0] > 1 } }

    // MARK: Keeping

    /// Keeps it, unless something ended on purpose since `epoch`. An earlier one of the same side is over.
    func put(_ k: Out, epoch: Int) {
        let old: Out? = lock.withLock {
            guard epoch == epochValue else { return nil }
            let old = out.firstIndex { $0.who == k.who }.map { out.remove(at: $0) }
            out.append(k)
            schedule()
            return old
        }
        if let old { over(old) }
    }

    func put(_ k: In, epoch: Int) {
        let old: In? = lock.withLock {
            guard epoch == epochValue else { return nil }
            let old = inc.firstIndex { $0.who == k.who }.map { inc.remove(at: $0) }
            inc.append(k)
            schedule()
            return old
        }
        if let old { over(old) }
    }

    func put(waiting items: [FileItems], for who: FilePeer, epoch: Int) {
        lock.withLock {
            guard epoch == epochValue, !items.isEmpty else { return }
            waiting.append(Waiting(who: who, items: items, until: deadline))
            schedule()
        }
    }

    func takeOut(_ who: FilePeer, where pick: (FileOutgoing) -> Bool = { _ in true }) -> Out? {
        lock.withLock {
            let now = Self.now()
            return out.firstIndex { $0.until > now && $0.who == who && pick($0.og) }.map { out.remove(at: $0) }
        }
    }

    func takeIn(_ who: FilePeer, where pick: (FileIncoming) -> Bool = { _ in true }) -> In? {
        lock.withLock {
            let now = Self.now()
            return inc.firstIndex { $0.until > now && $0.who == who && pick($0.inc) }.map { inc.remove(at: $0) }
        }
    }

    /// What a viewer that is back asks for.
    enum Found<K> {
        case it(K)
        /// Nothing yet: its last connection is still being put away, and can still leave it here.
        case later
        case nothing
    }

    // Both looks under one lock. Between two, the last connection could leave it here and be gone, and the transfer
    // would be given up.
    func find(out who: FilePeer, id: UInt32, offer: Data) -> Found<Out> {
        lock.withLock { find(&out, who) { $0.until > $1 && $0.who == who && $0.og.id == id && $0.offer == offer } }
    }

    func find(in who: FilePeer, id: UInt32, offer: Data) -> Found<In> {
        lock.withLock { find(&inc, who) { $0.until > $1 && $0.who == who && $0.inc.id == id && $0.offer == offer } }
    }

    private func find<K>(_ all: inout [K], _ who: FilePeer, _ pick: (K, TimeInterval) -> Bool) -> Found<K> {
        let now = Self.now()
        if let i = all.firstIndex(where: { pick($0, now) }) { return .it(all.remove(at: i)) }
        return live[who, default: 0] > 1 ? .later : .nothing
    }

    func takeWaiting(_ who: FilePeer) -> [FileItems] {
        lock.withLock {
            defer { waiting.removeAll { $0.who == who } }
            return waiting.filter { $0.who == who }.flatMap(\.items)
        }
    }

    func hasOut(_ who: FilePeer) -> Bool { lock.withLock { out.contains { $0.who == who } } }
    /// Asks `f` about the transfer from `who`.
    func withIn<T>(_ who: FilePeer, _ f: (In) -> T) -> T? { lock.withLock { inc.first { $0.who == who }.map(f) } }
    /// Does something for `who` wait?
    func waits(for who: FilePeer) -> Bool { lock.withLock { out.contains { $0.who == who } || inc.contains { $0.who == who } } }
    /// Is anything kept?
    public var isEmpty: Bool { lock.withLock { out.isEmpty && inc.isEmpty && waiting.isEmpty } }

    // MARK: Finished transfers

    func finish(_ who: FilePeer, id: UInt32, offer: Data, files: Int) {
        lock.withLock {
            let now = Self.now()
            finished.removeAll { $0.until <= now }
            if finished.count >= Self.finishedMax { finished.removeFirst() }
            finished.append(Finished(who: who, id: id, offer: offer, files: files, until: now + keepFor))
        }
    }

    /// `who` offers a new transfer `id`: a viewer that was restarted counts from 1 again, so what had that
    /// number before is another one.
    func offered(_ who: FilePeer, id: UInt32) { lock.withLock { finished.removeAll { $0.id == id && $0.who == who } } }

    /// How many files that finished transfer had.
    func wasFinished(_ who: FilePeer, id: UInt32, offer: Data) -> Int? {
        lock.withLock { finished.first { $0.until > Self.now() && $0.who == who && $0.id == id && $0.offer == offer }?.files }
    }

    // MARK: Ending

    /// Ends what is kept for `who` (nil = for everybody), on purpose: half files are deleted before this
    /// returns. Returns the ids. Nobody is told.
    @discardableResult
    public func forget(_ who: FilePeer? = nil) -> [UInt32] {
        let (o, i): ([Out], [In]) = lock.withLock {
            epochValue += 1
            let of = { (w: FilePeer) in who == nil || w == who }
            defer { out.removeAll { of($0.who) }; inc.removeAll { of($0.who) }; waiting.removeAll { of($0.who) } }
            return (out.filter { of($0.who) }, inc.filter { of($0.who) })
        }
        for k in i { k.inc.abort() }
        return o.map(\.og.id) + i.map(\.inc.id)
    }

    func over(_ k: Out) { onOver(false) }
    func over(_ k: In) { k.inc.abort(); onOver(true) }

    /// Under the lock: sees to it that what is kept ends in time.
    private func schedule() {
        guard !scheduled, let next = (out.map(\.until) + inc.map(\.until) + waiting.map(\.until)).min() else { return }
        scheduled = true
        queue.asyncAfter(wallDeadline: .now() + max(next - Self.now(), 0.01)) { [weak self] in self?.expire() }
    }

    private func expire() {
        let (o, i, w): ([Out], [In], Int) = lock.withLock {
            scheduled = false
            let now = Self.now()
            defer {
                out.removeAll { $0.until <= now }; inc.removeAll { $0.until <= now }; waiting.removeAll { $0.until <= now }
                schedule()
            }
            return (out.filter { $0.until <= now }, inc.filter { $0.until <= now }, waiting.filter { $0.until <= now }.count)
        }
        for k in o { over(k) }
        for k in i { over(k) }
        if o.isEmpty, w > 0 { onOver(false) }  // said once
    }
}
