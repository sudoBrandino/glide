import Foundation

/// The lists of files copied on this Mac that the other computer had read when the connection was lost, until it is back
/// (PROTOCOL.md §6.9). In memory only. Shared by all sessions of this Mac as a host; a session window has its own.
///
/// A viewer is often back before this Mac has put its last connection away. So this also knows the senders that still run.
public final class KeptClips: @unchecked Sendable {
    /// A list whose pastes may go on, if the viewer asks for it.
    struct Waiting {
        let clip: FileClipHost.Clip
        /// Of the message that the list was sent in.
        let sha256: Data
        let until: TimeInterval
        /// The viewer's side: whether the host was asked on this connection.
        enum Asked { case no, yes, later }
        var asked = Asked.no

        var files: Int { clip.files?.files.count ?? 0 }
    }

    /// What one connection leaves for the next one with the same side.
    struct Rest {
        /// The number of the last clip. The next connection counts on, so that no number means two things.
        var last: UInt32 = 0
        /// The oldest first.
        var waiting: [Waiting] = []
    }

    private struct Entry { let who: FilePeer; var rest: Rest }
    private struct Running {
        let who: FilePeer
        weak var clips: FileClipHost?
        /// Nothing of it goes on.
        var last = false
    }

    /// Most other sides whose lists are kept.
    static let most = 4
    private let keepFor: TimeInterval
    /// Most files in all lists of one side. The newest lists count first.
    let filesKept: Int
    private let lock = NSLock()
    private var entries: [Entry] = []
    /// The oldest first.
    private var running: [Running] = []
    private var expiring = false

    public convenience init(keepFor: TimeInterval = 120) { self.init(keepFor: keepFor, filesKept: 50_000) }
    init(keepFor: TimeInterval, filesKept: Int) { self.keepFor = keepFor; self.filesKept = filesKept }

    static func now() -> TimeInterval { KeptTransfers.now() }
    var deadline: TimeInterval { Self.now() + keepFor }

    /// Does something wait for `who`?
    public func waits(for who: FilePeer) -> Bool { lock.withLock { entries.contains { $0.who == who } } }

    // MARK: Connections

    /// A connection to `who` began. Returns the last number that an earlier one used.
    func enter(_ who: FilePeer, _ c: FileClipHost) -> UInt32 {
        lock.withLock {
            running.removeAll { $0.clips == nil }
            let numbers = running.filter { $0.who == who }.compactMap { $0.clips?.lastNumber } + entries.filter { $0.who == who }.map(\.rest.last)
            running.append(Running(who: who, clips: c))
            return numbers.max() ?? 0
        }
    }

    /// It is over. `rest`: what may go on.
    func leave(_ c: FileClipHost, _ rest: Rest?) {
        lock.withLock {
            guard let i = running.firstIndex(where: { $0.clips === c }) else { return }
            let r = running.remove(at: i)
            guard let rest, !r.last, !rest.waiting.isEmpty else { return }
            // What a connection before this one left, and nobody has asked for yet, is older.
            var all = rest
            if let i = entries.firstIndex(where: { $0.who == r.who }) {
                let old = entries.remove(at: i).rest
                all.last = max(all.last, old.last)
                all.waiting = (old.waiting.filter { o in !rest.waiting.contains { $0.clip.id == o.clip.id } } + rest.waiting).sorted { $0.clip.id < $1.clip.id }
            }
            all.waiting = fitting(all.waiting)
            entries.append(Entry(who: r.who, rest: all))
            if entries.count > Self.most { entries.removeFirst() }
            expire()
        }
    }

    /// The newest of `w`, as many as may be kept.
    func fitting(_ w: [Waiting]) -> [Waiting] {
        var files = 0
        return w.suffix(FileClipHost.clipsKept).reversed().prefix { files += $0.files; return files <= filesKept }.reversed()
    }

    /// What the last connections of `who` left, for `c`. `later`: one of them isn't put away yet, and may still leave something.
    func take(_ who: FilePeer, for c: FileClipHost) -> (rest: Rest?, later: Bool) {
        lock.withLock {
            let now = Self.now()
            var rest = entries.firstIndex { $0.who == who }.map { entries.remove(at: $0).rest }
            rest?.waiting.removeAll { $0.until <= now }
            return (rest, earlier(than: c).contains { running[$0].who == who && !running[$0].last && running[$0].clips != nil })
        }
    }

    /// Under the lock. nil, or one that isn't in it yet: all of them.
    private func earlier(than c: FileClipHost?) -> Range<Int> {
        0 ..< (c.flatMap { c in running.firstIndex { $0.clips === c } } ?? running.count)
    }

    // MARK: Ending

    /// Nothing goes on: for `who`, or for anybody. Not what runs now either, once its connection is lost. `before`: that
    /// one sees to itself.
    public func forget(_ who: FilePeer? = nil, before c: FileClipHost? = nil) {
        lock.withLock {
            entries.removeAll { who == nil || $0.who == who }
            for i in earlier(than: c) where who == nil || running[i].who == who { running[i].last = true }
        }
    }

    /// Another computer or user than `who` is there now.
    func forget(allBut who: FilePeer) {
        lock.withLock {
            entries.removeAll { $0.who != who }
            for i in running.indices where running[i].who != who { running[i].last = true }
        }
    }

    /// Under the lock: drops each list when its time is over, not when somebody asks for it.
    private func expire() {
        let now = Self.now()
        for i in entries.indices { entries[i].rest.waiting.removeAll { $0.until <= now } }
        entries.removeAll { $0.rest.waiting.isEmpty }
        guard !expiring, let next = entries.flatMap({ $0.rest.waiting.map(\.until) }).min() else { return }
        expiring = true
        DispatchQueue.global(qos: .utility).asyncAfter(wallDeadline: .now() + next - now + 0.01) { [weak self] in
            self?.lock.withLock { self?.expiring = false; self?.expire() }
        }
    }
}
