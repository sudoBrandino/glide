import Foundation

/// Files copied on the other computer, as files of this Mac (PROTOCOL.md §6.7, §6.8): the contents of the file
/// system that `NfsServer` serves. The same as `promised.rs` on Linux. Finder takes no promise of files from the
/// clipboard, only paths, so files that aren't here yet need paths too. Finder copies from them as from any folder, and
/// `FilePaste.Reader` fetches the contents while it reads.
final class PasteFolder: NfsFiles, @unchecked Sendable {
    /// Clips whose files stay: a paste of an older one may still run (as `FilePaste` keeps them).
    static let clipsKept = 4
    /// Always there. Glide reads it to find out whether macOS lets it (`PasteMount`).
    static let probe = ".glide", probeBytes = Data("Glide\n".utf8)
    /// Files read at once. Finder reads a few at a time.
    static let streamsMax = 32

    private struct Entry {
        var node: NfsNode
        var parent: UInt64
        /// In order, and by name (as `key` spells it).
        var children: [UInt64] = [], byName: [String: UInt64] = [:]
        var source: (listing: FilePaste.Listing, item: Int)?
        var bytes: Data?
    }

    private let paste: FilePaste
    private let lock = NSLock()
    private var entries: [UInt64: Entry] = [NfsAnswers.root: Entry(node: NfsNode(name: "", isDir: true), parent: NfsAnswers.root)]
    private var last = NfsAnswers.root
    private var clips: [(listing: FilePaste.Listing, folder: UInt64, tops: [String])] = []
    private var count = 0
    private var streams: [UInt64: Stream] = [:]
    private var ticking = false
    /// How long a read waits (`Stream`). Tests are quicker.
    var patience = Stream.patience, limit = Stream.limit, hold = Stream.hold
    /// The companion file (`._name`) of everything here. macOS takes it for the attributes of `name`, so a copy is marked
    /// as downloaded.
    private let mark: Data
    private var used = FilePaste.now()

    init(_ paste: FilePaste, mark: Data) {
        self.paste = paste; self.mark = mark
        // Spotlight leaves a volume alone that has this.
        _ = add(NfsAnswers.root, NfsNode(name: ".metadata_never_index", isDir: false), bytes: Data())
        _ = add(NfsAnswers.root, NfsNode(name: Self.probe, isDir: false, size: UInt64(Self.probeBytes.count)), bytes: Self.probeBytes)
    }

    /// How long ago somebody last read a file or got its path.
    var idle: TimeInterval { lock.withLock { streams.isEmpty ? FilePaste.now() - used : 0 } }

    /// Names are compared without regard to how accents are put together: programs here take them apart.
    private static func key(_ s: String) -> String { s.precomposedStringWithCanonicalMapping }

    /// Nil: the name is taken or no name at all.
    private func add(_ parent: UInt64, _ node: NfsNode, source: (FilePaste.Listing, Int)? = nil, bytes: Data? = nil) -> UInt64? {
        let key = Self.key(node.name)
        guard !node.name.isEmpty, !node.name.utf8.contains(UInt8(ascii: "/")), entries[parent]?.node.isDir == true, entries[parent]?.byName[key] == nil else { return nil }
        last += 1
        entries[last] = Entry(node: node, parent: parent, source: source, bytes: bytes)
        entries[parent]?.children.append(last)
        entries[parent]?.byName[key] = last
        return last
    }

    /// Puts the files of a clip there, unless they are. The paths of what was copied, relative to the mounted
    /// folder; none if a file couldn't get its mark or its place, because then none of them may be pasted.
    func place(_ l: FilePaste.Listing) -> [String] {
        lock.withLock {
            used = FilePaste.now()
            if let known = clips.first(where: { $0.listing === l }) { return known.tops }
            count += 1
            guard let folder = add(NfsAnswers.root, NfsNode(name: String(count), isDir: true)) else { return [] }
            var tops: [String] = []
            for (i, item) in l.items.enumerated() {
                // Every folder comes before what is in it.
                let parts = FileNames.parts(item.path), isDir = item.file == nil
                var dir: UInt64? = folder
                for p in parts.dropLast() { dir = dir.flatMap { entries[$0]?.byName[Self.key(p)] } }
                let mtime = item.mtimeMs
                guard let dir, let name = parts.last,
                      add(dir, NfsNode(name: name, isDir: isDir, size: item.size, mtimeMs: mtime), source: isDir ? nil : (l, i)) != nil,
                      add(dir, NfsNode(name: "._" + name, isDir: false, size: UInt64(mark.count), mtimeMs: mtime), bytes: mark) != nil
                else { remove(folder); return [] }
                if parts.count == 1 { tops.append("\(count)/\(name)") }
            }
            clips.append((l, folder, tops))
            while clips.count > Self.clipsKept { remove(clips.removeFirst().folder) }
            return tops
        }
    }

    private func remove(_ id: UInt64) {
        guard let e = entries.removeValue(forKey: id) else { return }
        entries[e.parent]?.children.removeAll { $0 == id }
        entries[e.parent]?.byName[Self.key(e.node.name)] = nil
        var gone = e.children
        while let c = gone.popLast() { gone += entries.removeValue(forKey: c)?.children ?? [] }
    }

    /// Ends every read. For the end of the session window or of Glide.
    func stop() {
        let all = lock.withLock { () -> [Stream] in defer { streams = [:] }; return Array(streams.values) }
        all.forEach { $0.stop() }
    }

    // MARK: NfsFiles

    func node(_ id: UInt64) -> NfsNode? { lock.withLock { entries[id]?.node } }
    func child(_ dir: UInt64, _ name: String) -> UInt64? { lock.withLock { entries[dir]?.byName[Self.key(name)] } }
    func children(_ dir: UInt64) -> [UInt64] { lock.withLock { entries[dir]?.children ?? [] } }

    func read(_ id: UInt64, offset: UInt64, count: Int, _ done: @escaping @Sendable (Result<Data, NfsStatus>) -> Void) {
        enum Found { case bytes(Data), stream(Stream), no(NfsStatus) }
        let found: Found = lock.withLock {
            guard let e = entries[id] else { return .no(.stale) }
            used = FilePaste.now()
            if let b = e.bytes { return .bytes(Data(b.dropFirst(Int(clamping: offset)).prefix(count))) }
            guard let (l, item) = e.source else { return .no(.isDir) }
            if let s = streams[id], s.takes(offset) { return .stream(s) }
            streams[id] = nil
            if streams.count >= Self.streamsMax {
                guard let old = streams.filter({ $0.value.idleSince != nil }).min(by: { $0.value.idleSince! < $1.value.idleSince! }) else { return .no(.tryLater) }
                streams[old.key] = nil
                old.value.stop()
            }
            let s = Stream(size: e.node.size, patience: patience, limit: limit, hold: hold) { [paste] in paste.reader(l, item: item) }
            streams[id] = s
            tick()
            return .stream(s)
        }
        switch found {
        case let .bytes(d): done(.success(d))
        case let .stream(s): s.read(offset, count, done)
        case let .no(e): done(.failure(e))
        }
    }

    /// Looks after the open files once a second, as long as there are any. With the lock held.
    private func tick() {
        guard !ticking else { return }
        ticking = true
        DispatchQueue.global(qos: .userInitiated).asyncAfter(deadline: .now() + 1) { [weak self] in
            guard let self else { return }
            let all = lock.withLock { () -> [Stream] in
                let now = FilePaste.now()
                for (id, s) in self.streams where s.idleSince.map({ now - $0 >= Stream.idle }) ?? false { self.streams[id] = nil; s.stop() }
                self.ticking = false
                if !self.streams.isEmpty { self.tick() }
                return Array(self.streams.values)
            }
            all.forEach { $0.answer() }
        }
    }

    /// The reads of one file. They come a little out of order, some twice, and the contents only from start to end, on
    /// a thread of their own. NFS doesn't say when a file is closed, so this ends when nothing was read for a while.
    final class Stream: @unchecked Sendable {
        /// What was fetched last stays for reads that come late or again.
        static let keep = 4 << 20
        static let idle: TimeInterval = 10
        /// A read further on waits this long for the ones before it. Then somebody jumps ahead, and what is
        /// between is fetched and dropped.
        static let order: TimeInterval = 0.3
        /// After this long the kernel is told to ask again, before it takes the whole folder for dead.
        static let patience: TimeInterval = 15
        /// After this long in all it's an error, however often the kernel has asked again. It must come before macOS
        /// gives up the whole folder (see the options in `PasteMount`), and every other paste with it.
        static let limit: TimeInterval = 55
        /// Finder tries once more right after an error. That hears the same at once, instead of waiting all over again.
        static let hold: TimeInterval = 5
        /// The kernel asks again after at most 30 s. Later than this it's somebody else who reads.
        static let returns: TimeInterval = 35

        private struct Ask {
            /// `first`: when the kernel first asked for this.
            let offset: UInt64, count: Int, since: TimeInterval, first: TimeInterval
            let done: @Sendable (Result<Data, NfsStatus>) -> Void
            var end: UInt64 { offset + UInt64(count) }
        }

        private let size: UInt64
        private let patience: TimeInterval, limit: TimeInterval, hold: TimeInterval
        private let make: () -> FilePaste.Reader?
        private let cond = NSCondition()
        private var asks: [Ask] = []
        /// What the kernel was told to ask for again, by offset: since when it waits, and when it was told.
        private var later: [UInt64: (first: TimeInterval, at: TimeInterval)] = [:]
        private var used = FilePaste.now()
        /// Only the thread uses it, but anybody may stop it.
        private var reader: FilePaste.Reader?
        private var fetching = false, reading = false
        private var window = Data(), start: UInt64 = 0
        private var over = false
        private var failedAt: TimeInterval?
        private var failed: Bool { failedAt != nil }

        init(size: UInt64, patience: TimeInterval, limit: TimeInterval, hold: TimeInterval, _ make: @escaping () -> FilePaste.Reader?) {
            self.size = size; self.patience = patience; self.limit = limit; self.hold = hold; self.make = make
        }

        private func locked<R>(_ f: () -> R) -> R { cond.lock(); defer { cond.unlock() }; return f() }

        /// After an error another try starts from the beginning, but not at once (`hold`), and what the kernel was told to
        /// ask for again hears of the error first.
        func takes(_ offset: UInt64) -> Bool { locked { !over && (failedAt.map { FilePaste.now() - $0 < hold } ?? true || waits(offset) != nil) } }
        /// With the lock held.
        private func waits(_ offset: UInt64) -> TimeInterval? { later[offset].flatMap { FilePaste.now() - $0.at < Self.returns ? $0.first : nil } }
        /// Nil: a read waits, or the kernel was told to ask again for what is on its way. The connection may be lost.
        var idleSince: TimeInterval? { locked { asks.isEmpty && !reading && !(failed && later.keys.contains { waits($0) != nil }) ? used : nil } }

        func read(_ offset: UInt64, _ count: Int, _ done: @escaping @Sendable (Result<Data, NfsStatus>) -> Void) {
            locked {
                used = FilePaste.now()
                asks.append(Ask(offset: offset, count: count, since: used, first: waits(offset) ?? used, done: done))
                later[offset] = nil
                // What is there is answered from there, also when the thread is through.
                if !fetching, !over, !failed, offset < start || offset + UInt64(count) > end {
                    fetching = true
                    Thread.detachNewThread { [self] in fetch() }
                }
                cond.broadcast()
            }
            answer()
        }

        func stop() {
            locked {
                over = true
                reader?.stop()
                cond.broadcast()
            }
            answer()
        }

        private var end: UInt64 { start + UInt64(window.count) }

        /// Answers what can be answered now.
        func answer() {
            let ready = locked { () -> [(Ask, Result<Data, NfsStatus>)] in
                var ready: [(Ask, Result<Data, NfsStatus>)] = []
                let now = FilePaste.now()
                func isHere(_ a: Ask) -> Bool { a.offset >= start && a.end <= end }
                if !over, !failed, asks.contains(where: { !isHere($0) && now - $0.first >= limit }) {
                    failedAt = now
                    reader?.giveUp()
                }
                asks.removeAll { a in
                    if isHere(a) {
                        ready.append((a, .success(Data(window.dropFirst(Int(a.offset - start)).prefix(a.count)))))
                    } else if failed {
                        ready.append((a, .failure(.io)))
                    } else if over || now - a.since >= patience {
                        ready.append((a, .failure(.tryLater)))
                        later[a.offset] = (a.first, now)
                    } else { return false }
                    return true
                }
                if !ready.isEmpty { used = FilePaste.now() }
                return ready
            }
            for (a, r) in ready { a.done(r) }
        }

        /// How far to fetch now. With the lock held.
        private var target: UInt64? {
            guard let a = asks.filter({ $0.offset >= start && $0.end > end }).min(by: { $0.offset < $1.offset }) else { return nil }
            return a.offset <= end || FilePaste.now() - a.since >= Self.order ? a.end : nil
        }

        private func fetch() {
            cond.lock()
            while !over, !failed {
                if asks.contains(where: { $0.offset < start }) { (reader, window, start) = (nil, Data(), 0) }
                guard let to = target else {
                    if end == size, asks.isEmpty { break }  // all of it is there or was
                    _ = cond.wait(until: Date(timeIntervalSinceNow: asks.isEmpty ? 1 : 0.05))
                    continue
                }
                if reader == nil { reader = make() }
                guard let r = reader else { failedAt = FilePaste.now(); break }
                let n = Int(min(to - end, 256 << 10))
                reading = true
                cond.unlock()
                let d = try? r.read(n)
                cond.lock()
                reading = false; used = FilePaste.now()
                if let d, d.count == n {
                    window.append(d)
                    let extra = window.count - Self.keep
                    if extra > 0 { window = Data(window.dropFirst(extra)); start += UInt64(extra) }
                } else if !failed { failedAt = FilePaste.now() }
                cond.unlock()
                answer()
                cond.lock()
            }
            reader = nil
            fetching = false
            cond.unlock()
            answer()
        }
    }
}
