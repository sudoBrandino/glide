import Foundation

/// What the file window shows and asks for: the folders of the computer at the other end (PROTOCOL.md §15).
/// Knows nothing of windows and connections. Main thread only.
///
/// The host's numbers for things are good on one connection only, and it forgets the oldest. So this keeps the
/// names of the way to a folder as well, and follows them again when the numbers are gone.
public final class FileBrowser {
    /// A folder on the way to the one that is open.
    public struct Step: Equatable, Sendable {
        /// nil: from an earlier connection, or forgotten by the host.
        public internal(set) var id: UInt32?
        public var name: String
    }

    public enum Order: Sendable { case name, date, size }

    /// Home, Desktop, …, the drives.
    public private(set) var places: [FolderEntry] = []
    /// From a place to the open folder. Empty until the places are here.
    public private(set) var path: [Step] = []
    /// What is in the open folder, sorted.
    public private(set) var entries: [FolderEntry] = []
    /// Parts of it are still on their way.
    public private(set) var loading = false
    /// Why the open folder can't be shown.
    public private(set) var problem: String?
    /// There is more in it than a host lists.
    public private(set) var cutShort = false
    public private(set) var order = Order.name
    public private(set) var ascending = true
    /// Hidden files too.
    public var showsHidden = false { didSet { if showsHidden != oldValue { reload() } } }

    public var onChange: () -> Void = {}
    /// Something to tell the person that isn't about the open folder as a whole.
    public var onNote: (String) -> Void = { _ in }
    /// The folder with this id was made here. It is in `entries` then.
    public var onMade: (UInt32) -> Void = { _ in }
    /// What was saved, or nil if not all of it arrived.
    public typealias Got = ([URL]?) -> Void
    public struct Download {
        public var dir: URL
        public var only: FileTransferEngine.Asked
        public var done: Got?
    }
    /// This question is about to ask for that download. The answer comes to `ViewerFiles.heard`, which takes it from there.
    public var onGetting: (UInt32, Download) -> Void = { _, d in d.done?(nil) }

    /// The other computer's name.
    public var peer: String
    /// To the connection that is there now. A closure of `putting` keeps the one it was made for.
    private var send: (FolderMessage) -> Void = { _ in }
    private var back: [[Step]] = [], forward: [[Step]] = []
    private static let historyMax = 100

    private var lastRequest: UInt32 = 0
    /// The question that runs, and what came for it.
    private var asking: UInt32?
    private var parts: [FolderEntry] = []
    /// A host lists no more than this (§15.3), and no more is kept of one that does.
    static let entriesMax = 100_000
    /// More than this are sorted away from the main thread. The first ones show at once, then twice as many each time.
    static let sortedHere = 4000
    /// What `entries` are, or will be once they are sorted, and whether that is the whole folder.
    private var latest: (entries: [FolderEntry], done: Bool) = ([], false)
    /// Counts these: an order that was found for something older doesn't count.
    private var shows = 0
    /// Names still to follow, while a way is looked up by its names. nil = the open folder itself is asked for.
    private var follow: [String]?
    /// The numbers were gone once already for this folder.
    private var lookedUp = false
    private var getting: Set<UInt32> = []
    private var making: Set<UInt32> = []
    /// The folder made here, until the list that has it is here.
    private var made: UInt32?

    public init(peer: String) { self.peer = peer }

    public var canGoBack: Bool { !back.isEmpty }
    public var canGoForward: Bool { !forward.isEmpty }
    public var canGoUp: Bool { path.count > 1 }
    /// Things can be put into the open folder.
    public var folder: UInt32? { problem == nil && follow == nil && !path.isEmpty ? path.last?.id : nil }

    // MARK: Going somewhere

    /// A connection is there: shows the folder that was open, or the first place. `send` goes to this connection
    /// and no other, and can be called on any thread.
    public func connected(_ send: @escaping (FolderMessage) -> Void) {
        forgetNumbers()
        self.send = send
        look(up: path.map(\.name))
    }

    /// The connection is gone. What was shown stays, but nothing can be done with it.
    public func disconnected(_ why: String) {
        forgetNumbers()
        send = { _ in }
        problem = why
        onChange()
    }

    public static func canOpen(_ e: FolderEntry) -> Bool { [.folder, .linkToFolder, .start].contains(e.kind) }
    public static func canGet(_ e: FolderEntry) -> Bool { [.folder, .file, .linkToFolder, .linkToFile].contains(e.kind) }

    public func open(_ e: FolderEntry) {
        guard Self.canOpen(e) else { return }
        go(e.kind == .start ? [Step(id: e.id, name: e.name)] : path + [Step(id: e.id, name: e.name)])
    }

    /// The folder `path[i]`.
    public func open(step i: Int) { if path.indices.contains(i), i < path.count - 1 { go(Array(path[...i])) } }
    public func goUp() { open(step: path.count - 2) }

    public func goBack() {
        guard let p = back.popLast() else { return }
        forward.append(path)
        show(p)
    }

    public func goForward() {
        guard let p = forward.popLast() else { return }
        back.append(path)
        show(p)
    }

    public func reload() {
        guard !path.isEmpty else { return look(up: []) }
        lookedUp = false
        ask()
    }

    private func go(_ p: [Step]) {
        guard p != path else { return reload() }
        if !path.isEmpty { back.append(path) }
        if back.count > Self.historyMax { back.removeFirst() }
        forward = []
        show(p)
    }

    private func show(_ p: [Step]) {
        path = p; clear(); lookedUp = false
        ask()
    }

    private func forgetNumbers() {
        // The next connection's numbers start again: an old one would mean another folder there.
        let without = { (s: [Step]) in s.map { Step(id: nil, name: $0.name) } }
        path += (follow ?? []).map { Step(id: nil, name: $0) }
        path = without(path); back = back.map(without); forward = forward.map(without)
        places = []; clear()
        asking = nil; follow = nil; parts = []; loading = false
        getting = []; making = []; made = nil
    }

    // MARK: Asking

    private func next() -> UInt32 { lastRequest &+= 1; return lastRequest }

    /// Asks for the open folder.
    private func ask() {
        guard let id = path.last?.id else { return look(up: path.map(\.name)) }
        follow = nil
        request(id)
    }

    /// Finds the way again by its names, from the places on.
    private func look(up names: [String]) {
        lookedUp = true
        follow = names
        path = []
        request(FolderMessage.start)
    }

    private func request(_ folder: UInt32) {
        let r = next()
        asking = r; parts = []; loading = true; problem = nil; cutShort = false
        shows += 1; latest = ([], false)
        send(.open(request: r, folder: folder, flags: showsHidden ? FolderMessage.hidden : 0))
        onChange()
    }

    public func handle(_ m: FolderMessage) {
        switch m {
        case let .listing(r, status, detail, more, e):
            guard r == asking else { return }  // of a folder that was left
            parts += e.prefix(Self.entriesMax - parts.count).map(\.named)
            // Too much to list: what is here counts.
            let full = parts.count == Self.entriesMax && (more || e.count > Self.entriesMax)
            let some = full || status == FileStatus.tooLarge && !more
            guard status == FileStatus.ok || some else { return failed(status, detail) }
            guard !more || full else {
                // (The rest is only shown once it is worth the sorting.)
                if follow == nil, parts.count <= Self.sortedHere || parts.count >= 2 * latest.entries.count { show(parts, done: false) }
                return
            }
            asking = nil
            if follow != nil { return found() }
            cutShort = some
            let all = parts
            parts = []
            show(all, done: true)
        case let .result(r, status, detail, id):
            if getting.remove(r) != nil {
                guard status == FileStatus.ok else { return onNote("Not downloaded: \(text(status, detail))") }
                if !detail.isEmpty { onNote(clean(detail)) }
            } else if making.remove(r) != nil {
                guard status == FileStatus.ok else { return onNote("The folder wasn't made: \(text(status, detail))") }
                made = id
                reload()
            }
            // (`put`: the answer to the offer says the same.)
        case .open, .get, .put, .new: break
        }
    }

    private func clear() { shows += 1; latest = ([], false); entries = [] }

    /// Shows `e` in its order: at once, or as soon as that is found. `done`: it is the whole folder.
    private func show(_ e: [FolderEntry], done: Bool) {
        shows += 1
        latest = (e, done)
        let now = shows, order = order, up = ascending
        let show = { [self] (sorted: [FolderEntry]) in
            entries = sorted
            if done { loading = false }
            onChange()
            guard done else { return }
            if let id = made, entries.contains(where: { $0.id == id }) { onMade(id) }
            made = nil
        }
        if e.count <= Self.sortedHere { return show(Self.sorted(e, order, up)) }
        DispatchQueue.global(qos: .userInitiated).async {
            let s = Self.sorted(e, order, up)
            DispatchQueue.main.async { [self] in if shows == now { show(s) } }
        }
    }

    /// A list on the way to the wanted folder is complete.
    private func found() {
        let all = parts
        parts = []
        if path.isEmpty {
            places = all
            guard let first = all.first else {
                follow = nil; loading = false
                problem = "\(peer) shows no folders"
                return onChange()
            }
            let names = follow ?? []
            // A drive that isn't there any more, or the first time: the first place.
            let start = all.first { $0.name == names.first }
            follow = start == nil ? [] : Array(names.dropFirst())
            path = [Step(id: (start ?? first).id, name: (start ?? first).name)]
        } else if let want = follow?.first {
            guard let e = all.first(where: { $0.name == want && Self.canOpen($0) }) else {
                // It isn't there any more: the folder that it was in.
                follow = nil
                return show(all, done: true)
            }
            follow?.removeFirst()
            path.append(Step(id: e.id, name: e.name))
        }
        if follow?.isEmpty != false { follow = nil }
        if let id = path.last?.id { request(id) }
    }

    private func failed(_ status: UInt8, _ detail: String) {
        // The number is gone, or the folder: one look by name tells.
        if status == FileStatus.nothing, !lookedUp, !path.isEmpty { return look(up: path.map(\.name)) }
        // The rest of the way stays known, for the next try.
        path += (follow ?? []).map { Step(id: nil, name: $0) }
        asking = nil; follow = nil; parts = []; clear(); loading = false; made = nil
        problem = text(status, detail)
        onChange()
    }

    private func clean(_ s: String) -> String { LogText.oneLine(s, max: 300).trimmingCharacters(in: .whitespaces) }

    private func text(_ status: UInt8, _ detail: String) -> String {
        switch status {
        case FileStatus.nothing: return "it isn't there any more"
        case FileStatus.noAccess: return "the person signed in on \(peer) isn't allowed to open it"
        default:
            let d = clean(detail)
            return d.isEmpty ? FileStatus.text(status) : d
        }
    }

    // MARK: Doing something

    /// Downloads these things of the open folder into `dir`. `done` runs once, on any queue.
    public func get(_ ids: [UInt32], into dir: URL, done: Got? = nil) {
        let want = Set(ids), things = entries.filter { want.contains($0.id) && Self.canGet($0) }, ids = things.map(\.id)
        guard !ids.isEmpty, problem == nil else { done?(nil); return }
        guard ids.count <= Int(UInt16.max) else {
            done?(nil)
            return onNote("Not downloaded: that is too much at once")
        }
        let r = next()
        getting.insert(r)
        onGetting(r, Download(dir: dir, only: .init(things.map { ($0.name, Self.canOpen($0)) }), done: done))
        send(.get(request: r, ids: ids))
    }

    /// Tells the host that a transfer goes into the open folder, or into a folder that it shows. nil: nothing can be
    /// put there now. The closure can run on any thread.
    public func putting(into e: FolderEntry? = nil) -> ((UInt32) -> Void)? {
        guard let open = folder, e.map(Self.canOpen) ?? true else { return nil }
        let folder = e?.id ?? open
        let r = next(), send = send
        return { send(.put(request: r, folder: folder, transfer: $0)) }
    }

    public func makeFolder(_ name: String) {
        let n = name.trimmingCharacters(in: .whitespacesAndNewlines)
        guard let folder, !n.isEmpty else { return }
        let r = next()
        making.insert(r)
        send(.new(request: r, folder: folder, name: n))
    }

    // MARK: Order

    public func sort(by o: Order, ascending up: Bool) {
        order = o; ascending = up
        // (While a folder is read again, the old list is still there.)
        latest.entries.isEmpty && !entries.isEmpty ? show(entries, done: false) : show(latest.entries, done: latest.done)
    }

    /// Folders first, as on the computers this shows most.
    private static func sorted(_ e: [FolderEntry], _ order: Order, _ ascending: Bool) -> [FolderEntry] {
        let byName = { (a: FolderEntry, b: FolderEntry) -> Bool in
            let c = a.name.localizedStandardCompare(b.name)
            return c == .orderedSame ? a.id < b.id : c == .orderedAscending
        }
        return e.sorted { a, b in
            let f = canOpen(a)
            if f != canOpen(b) { return f }
            let (x, y) = ascending ? (a, b) : (b, a)
            switch order {
            case .date where x.mtimeMs != y.mtimeMs: return x.mtimeMs < y.mtimeMs
            case .size where x.size != y.size && !f: return x.size < y.size
            case .name: return byName(x, y)
            default: return byName(a, b)
            }
        }
    }
}
