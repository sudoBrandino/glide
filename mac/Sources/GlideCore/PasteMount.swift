import Foundation

/// `PasteFolder` as a folder of this Mac, from when something was copied on the other computer until nobody can
/// need it any more. macOS mounts it for the user alone: no admin rights, not in Finder's sidebar.
///
/// To macOS it is a network volume, so the person decides once whether Glide may read there. The pasteboard takes the
/// path of a file only from a program that may read it, and doesn't ask, it only refuses. So Glide reads something
/// itself, and lets macOS ask, before it says that anything can be pasted.
///
/// It must never outlive Glide, because programs that look into a folder nobody serves have to wait. So a small
/// shell script holds on to it: it reads from a pipe whose other end is here, and takes the folder away when that closes,
/// however Glide ends. If the script was ended too, `tidy` does it at the next start.
public final class PasteMount: @unchecked Sendable {
    /// What macOS does. Tests have their own.
    struct System: Sendable {
        /// Starts what takes `dir` away again. The result does so now, and waits for it. Nil: that isn't possible.
        var keeper: @Sendable (_ dir: String) -> (@Sendable () -> Void)?
        /// Mounts what is served in `dir`. False: macOS refused.
        var mount: @Sendable (_ dir: String) -> Bool
        /// Reads a file in the mounted folder. Blocks for as long as macOS asks the person whether Glide may.
        var read: @Sendable (_ file: String) -> Look
        /// Whether it is still mounted. Never waits.
        var isMounted: @Sendable (_ dir: String) -> Bool
        /// Where the folder goes: only this user can look in there.
        var parent: URL
        /// Call back later, outside the lock. A slow read suggests macOS is asking the person.
        var whenSlow: @Sendable (@escaping @Sendable () -> Void) -> Void = {
            DispatchQueue.global(qos: .userInitiated).asyncAfter(deadline: .now() + 2, execute: $0)
        }
    }

    enum Look: Equatable {
        case may
        /// The person said no, now or earlier.
        case mayNot
        case broken
    }

    public enum Answer: Equatable, Sendable {
        case ready
        /// macOS didn't mount the folder, or nothing can be read in it.
        case refused
        /// The person doesn't let Glide read network volumes.
        case notAllowed
        /// `end` was called.
        case over
    }

    private enum State { case off, mounting, on(Mounted) }

    private struct Mounted {
        let root: URL, socket: NfsSocket, remove: @Sendable () -> Void, since = FilePaste.now()
        var dir: String { root.deletingLastPathComponent().path }
    }

    /// Nothing was pasted for this long and nothing can be: the folder goes. A program may still have a path in it.
    var linger: TimeInterval = 120

    /// How often it is checked that macOS still has the folder.
    var checks: TimeInterval = 2
    /// macOS gave the folder up by itself, so the paths that programs got lead nowhere. `prepare` makes a new one. Set
    /// before the first `prepare`; called on any thread. Not if it went at once, or this would never end.
    public var gone: (@Sendable () -> Void)?
    var livesFor: TimeInterval = 10

    private let paste: FilePaste
    private let folder: PasteFolder
    private let system: System
    private let cond = NSCondition()
    private var state = State.off
    private var wanted = false, ended = false, checking = false
    private struct Waiter { let asking: @Sendable () -> Void, ready: @Sendable (Answer) -> Void }
    private var waiting: [Waiter] = []
    /// A read has begun that says whether Glide may. `asks`: it takes so long that macOS must be asking the person.
    private var looking = false, asks = false
    /// The timer of a finished read may go off during the next one, in the very same folder.
    private var readNumber = 0
    /// The last read worked.
    private var allowed = false
    /// Mounts and unmounts, one after the other.
    private let queue = DispatchQueue(label: "glide.files.mount", qos: .userInitiated)

    /// False on a macOS where nobody has tried this yet, and once macOS has refused twice in a row. Then this Mac
    /// doesn't say that it can do this, and copied files go to the download folder as before.
    public static var works: Bool { tried && lock.withLock { refusals < 2 } }
    /// macOS 14 waits for a try by hand. Nothing else has to change to let it in, but the docs name macOS 15.
    private static var tried: Bool { if #available(macOS 15, *) { return true } else { return false } }
    private static let lock = NSLock()
    private static var refusals = 0
    private static let reads = NSLock()

    public convenience init(_ paste: FilePaste) {
        self.init(paste, mark: AppleDouble.file([(Quarantine.attribute, Data(Quarantine.value().utf8))]), system: .mac)
    }

    init(_ paste: FilePaste, mark: Data, system: System) {
        self.paste = paste; self.system = system
        folder = PasteFolder(paste, mark: mark)
    }

    deinit { end() }

    private func locked<R>(_ f: () -> R) -> R { cond.lock(); defer { cond.unlock() }; return f() }

    /// Files are to be pasted from now on. `ready` hears, on any thread, whether they can be: the folder is there, and
    /// Glide has read in it. After a no that is tried each time, because it can be allowed later in System Settings.
    /// `asking`: macOS asks the person now, and `ready` waits for the answer.
    public func prepare(asking: @escaping @Sendable () -> Void = {}, _ ready: @escaping @Sendable (Answer) -> Void) {
        let (known, late): (Answer?, Bool) = locked {
            guard !ended else { return (.over, false) }
            wanted = true
            _ = dropIfGone()
            if case .on = state, allowed { return (.ready, false) }
            waiting.append(Waiter(asking: asking, ready: ready))
            switch state {
            case let .on(m): look(m)
            case .off:
                state = .mounting
                queue.async { [self] in mount() }
            case .mounting: break
            }
            return (nil, looking && asks)
        }
        if let known { ready(known) } else if late { asking() }
    }

    /// With the lock held. On a thread of its own, which may stand still until somebody comes to this Mac.
    private func look(_ m: Mounted) {
        guard !looking else { return }
        (looking, asks) = (true, false)
        readNumber &+= 1
        let file = m.root.appendingPathComponent(PasteFolder.probe).path
        Thread.detachNewThread { [weak self, read = system.read] in
            // One at a time, so that macOS asks one question, however many sessions there are.
            let l = Self.reads.withLock { read(file) }
            self?.looked(l, m.root)
        }
        system.whenSlow { [weak self, number = readNumber] in
            guard let self else { return }
            let tell: [Waiter] = locked {
                guard self.looking, self.readNumber == number, !self.asks, !self.ended else { return [] }
                self.asks = true
                return self.waiting
            }
            tell.forEach { $0.asking() }
        }
    }

    private func looked(_ l: Look, _ root: URL) {
        let (tell, gone): ([Waiter], Mounted?) = locked {
            looking = false
            defer { waiting = []; check() }
            guard case let .on(m) = state, m.root == root else { return (waiting, nil) }  // `end` told them
            allowed = l == .may
            if l != .mayNot { Self.count(refused: l == .broken) }
            guard l == .broken else { return (waiting, nil) }
            state = .off  // the next copy tries again
            return (waiting, m)
        }
        if let gone { queue.async { Self.remove(gone) } }
        let a: Answer = l == .may ? .ready : l == .mayNot ? .notAllowed : .refused
        tell.forEach { $0.ready(a) }
    }

    private static func count(refused: Bool) { lock.withLock { refusals = refused ? refusals + 1 : 0 } }

    /// With the lock held. Whether macOS has given the folder up. While a read is on its way, that one says it.
    private func dropIfGone(_ broken: Bool = false) -> Bool {
        guard case let .on(m) = state, !looking, broken || !system.isMounted(m.dir) else { return false }
        (state, allowed) = (.off, false)
        queue.async { Self.remove(m) }
        if wanted, FilePaste.now() - m.since >= livesFor, let gone { DispatchQueue.global(qos: .userInitiated).async { gone() } }
        return true
    }

    /// With the lock held: looks now and then, as long as there is a folder.
    private func watch(_ root: URL) {
        queue.asyncAfter(deadline: .now() + checks) { [weak self] in
            self?.locked {
                guard let self, case let .on(m) = self.state, m.root == root, !self.dropIfGone() else { return }
                self.watch(root)
            }
        }
    }

    /// `no` hears, on any thread, if Glide may not read there any more. What runs isn't held up.
    public func recheck(_ no: @escaping @Sendable () -> Void) {
        guard let m: Mounted = locked({ if case let .on(m) = state { m } else { nil } }) else { return }
        let file = m.root.appendingPathComponent(PasteFolder.probe).path
        Thread.detachNewThread { [weak self, read = system.read] in
            switch read(file) {
            case .may: break
            case .mayNot: no()
            case .broken: self?.locked {
                guard let self, case let .on(now) = self.state, now.root == m.root else { return }
                _ = self.dropIfGone(true)
            }
            }
        }
    }

    /// Something says that Glide may not read there after all: the next `prepare` finds out.
    public func doubt() { locked { allowed = false } }

    /// Nothing new can be pasted. What runs goes on.
    public func release() {
        locked {
            wanted = false
            check()
        }
    }

    /// Nothing is read any more, and the folder goes.
    public func end() {
        let (gone, tell): (Mounted?, [Waiter]) = locked {
            ended = true; wanted = false
            guard case let .on(m) = state else { return (nil, []) }  // `mount` tells them
            state = .off
            defer { waiting = [] }
            return (m, waiting)
        }
        tell.forEach { $0.ready(.over) }
        folder.stop()
        if let gone { queue.async { Self.remove(gone) } }
    }

    private static func remove(_ m: Mounted) {
        // While it is still served: macOS may have a last question.
        m.remove()
        m.socket.stop()
    }

    private func mount() {
        let m = make()
        let (tell, unused, over): ([Waiter], Mounted?, Bool) = locked {
            defer { cond.broadcast() }
            state = .off  // without it, the next copy tries again
            if !ended, let m {
                (state, allowed) = (.on(m), false)
                look(m)
                watch(m.root)
                return ([], nil, false)
            }
            defer { waiting = [] }
            return (waiting, m, ended)
        }
        if m == nil { Self.count(refused: true) }
        if let unused { Self.remove(unused) }
        tell.forEach { $0.ready(over ? .over : .refused) }
    }

    private func make() -> Mounted? {
        // Short: the path of a socket has at most 103 bytes. The number of this process is for `tidy`.
        let dir = system.parent.appendingPathComponent("\(Self.prefix)\(getpid()).\(String(UInt32.random(in: .min ... .max), radix: 36))")
        guard mkdir(dir.path, 0o700) == 0 else { return nil }
        let at = dir.appendingPathComponent("m")
        guard mkdir(at.path, 0o700) == 0, let socket = try? NfsSocket(in: dir, NfsAnswers(folder)) else { rmdir(at.path); rmdir(dir.path); return nil }
        guard let remove = system.keeper(dir.path) else { socket.stop(); rmdir(at.path); rmdir(dir.path); return nil }
        let m = Mounted(root: at, socket: socket, remove: remove)
        guard system.mount(dir.path) else { Self.remove(m); return nil }
        return m
    }

    /// Looks now and then whether the folder can go. With the lock held.
    private func check() {
        guard case .on = state, !wanted, !checking else { return }
        checking = true
        queue.asyncAfter(deadline: .now() + max(linger / 4, 0.02)) { [weak self] in
            guard let self else { return }
            let gone: Mounted? = locked {
                self.checking = false
                guard case let .on(m) = self.state, !self.wanted else { return nil }
                guard !self.paste.busy, !self.looking, self.folder.idle >= self.linger else { self.check(); return nil }
                self.state = .off
                return m
            }
            if let gone { Self.remove(gone) }
        }
    }

    public enum Refusal: Error, Equatable {
        /// The person has heard why.
        case told
        /// The other computer takes long to list the files. It will be done at one of the next tries.
        case slow
        /// It sent other files than it announced.
        case others
    }

    /// Where the files of a clip are: the start of a paste. Blocks, at most for `wait`. `items`: how many the other
    /// computer announced.
    public func files(_ clip: FilePaste.Clip, wait: TimeInterval) -> Result<[URL], Refusal> {
        let end = Date(timeIntervalSinceNow: wait)
        let listing: FilePaste.Listing
        switch paste.listing(gen: clip.gen, clip: clip.id, wait: wait) {
        case let .success(l): listing = l
        case .failure(.waiting): return .failure(.slow)
        case .failure: return .failure(.told)
        }
        let root: URL? = locked {
            if !ended, dropIfGone() {
                state = .mounting
                queue.async { [self] in mount() }
            }
            while case .mounting = state { guard cond.wait(until: end) else { break } }
            if case let .on(m) = state { return m.root }
            return nil
        }
        guard let root else { return .failure(.told) }
        let tops = folder.place(listing)
        guard !tops.isEmpty, tops.count <= clip.items else { return .failure(.others) }
        return .success(tops.map { t in FileNames.parts(t).reduce(root) { $0.appendingPathComponent($1) } })
    }

    // MARK: What an earlier Glide left

    static let prefix = "glide.paste."

    /// Takes away the folders of Glide processes that are gone. At the start, on any queue.
    public static func tidy() { tidy(System.mac) }

    static func tidy(_ system: System) {
        for name in (try? FileManager.default.contentsOfDirectory(atPath: system.parent.path)) ?? [] where name.hasPrefix(prefix) {
            guard let pid = Int32(name.dropFirst(prefix.count).prefix { $0 != "." }), pid > 0, kill(pid, 0) != 0, errno == ESRCH else { continue }
            system.keeper(system.parent.appendingPathComponent(name).path)?()
        }
    }
}

extension PasteMount.System {
    /// Nothing in here is ever deleted with what is in it: only the socket, and folders that are empty.
    static let script = """
    trap '' HUP INT TERM
    read -r _
    /sbin/umount -f "$1/m" 2>/dev/null
    rm -f "$1/s"
    rmdir "$1/m" "$1" 2>/dev/null
    """

    static let mac = PasteMount.System(keeper: { dir in
        let p = Process(), pipe = Pipe(), over = DispatchSemaphore(value: 0)
        p.executableURL = URL(fileURLWithPath: "/bin/sh")
        p.arguments = ["-c", script, "sh", dir]
        p.standardInput = pipe
        (p.standardOutput, p.standardError) = (FileHandle.nullDevice, FileHandle.nullDevice)
        p.terminationHandler = { _ in over.signal() }
        guard (try? p.run()) != nil else { return nil }
        let hold = Hold(pipe.fileHandleForWriting)
        return {
            hold.close()
            _ = over.wait(timeout: .now() + 10)
        }
    }, mount: { dir in
        // Read only, and nothing in it can be started with other rights. `nobrowse`: Finder, Spotlight and Time Machine
        // leave it alone, and with `soft` macOS shows no question about a server that doesn't answer.
        // Nobody waits for ever, also if Glide is there but frozen (mount_nfs(8), and Apple's published source): `soft`
        // ends each request after some tries, and `deadtimeout` seconds after macOS first found that nobody answers, it
        // gives up the whole mount by itself, so all programs get an error. That is a little more than a minute in all.
        // The 60 s must not be less: `PasteFolder` ends a read that nothing comes for with an error after 55 s. Until then
        // it says "try later", and without `mutejukebox` macOS takes the second of these in a row (after 34 s) for a
        // server that doesn't answer.
        let options = ["vers=3", "ro", "nosuid", "nodev", "soft", "intr", "nolocks", "mutejukebox", "deadtimeout=60", "rsize=\(NfsAnswers.readMax)", "readahead=1",
                       "proto=ticotsord", "port=\(dir)/s", "mountport=\(dir)/s", "nobrowse", "nfc", "acregmin=60", "acdirmin=60"]
        let p = Process(), over = DispatchSemaphore(value: 0)
        p.executableURL = URL(fileURLWithPath: "/sbin/mount_nfs")
        p.arguments = ["-o", options.joined(separator: ","), "<\(dir)/s>:/", "\(dir)/m"]
        (p.standardInput, p.standardOutput, p.standardError) = (FileHandle.nullDevice, FileHandle.nullDevice, FileHandle.nullDevice)
        p.terminationHandler = { _ in over.signal() }
        guard (try? p.run()) != nil else { return false }
        guard over.wait(timeout: .now() + 10) == .success else { p.terminate(); return false }
        return p.terminationStatus == 0
    }, read: { file in
        // EPERM is the person's no.
        func why() -> PasteMount.Look { errno == EPERM || errno == EACCES ? .mayNot : .broken }
        let fd = open(file, O_RDONLY | O_CLOEXEC)
        guard fd >= 0 else { return why() }
        defer { close(fd) }
        var b = [UInt8](repeating: 0, count: PasteFolder.probeBytes.count)
        let n = b.withUnsafeMutableBytes { Foundation.read(fd, $0.baseAddress, $0.count) }
        if n < 0 { return why() }
        return Data(b.prefix(n)) == PasteFolder.probeBytes ? .may : .broken
    }, isMounted: { dir in
        // macOS's list, not the folder: that could wait. `dir` has a name of its own, and macOS writes what is before it
        // in another way.
        let end = "/" + (dir as NSString).lastPathComponent + "/m"
        #if canImport(Darwin)
        return HostDisks.Mounts.now().all.contains { $0.at.hasSuffix(end) }
        #else
        return false
        #endif
    }, parent: FileManager.default.temporaryDirectory)

    /// The end of the pipe that says Glide is there.
    private final class Hold: @unchecked Sendable {
        private let lock = NSLock()
        private var handle: FileHandle?
        init(_ h: FileHandle) { handle = h }
        func close() { lock.withLock { try? handle?.close(); handle = nil } }
    }
}

/// The file `._name` in which macOS keeps the extended attributes of `name` where a file system has none.
enum AppleDouble {
    static func file(_ attributes: [(name: String, value: Data)]) -> Data {
        // Each entry starts at a multiple of 4; the values follow all entries.
        let sizes = attributes.map { (11 + $0.name.utf8.count + 1 + 3) & ~3 }, start = 120 + sizes.reduce(0, +)
        var entries = Data(), values = Data()
        for ((name, value), size) in zip(attributes, sizes) {
            var e = XdrWriter()
            e.u32(UInt32(start + values.count)); e.u32(UInt32(value.count))
            var d = e.data + [0, 0, UInt8(name.utf8.count + 1)] + Data(name.utf8)
            d.append(Data(count: size - d.count))
            entries.append(d); values.append(value)
        }
        let total = UInt32(start + values.count)
        var head = XdrWriter()
        head.u32(0x0005_1607); head.u32(0x0002_0000); head.fixed(Data("Mac OS X        ".utf8))
        // Two parts: the Finder information (with the attributes in it), and an empty resource fork.
        var parts = XdrWriter()
        for v in [9, 50, total - 50, 2, total, 0] { parts.u32(v) }
        var attr = XdrWriter()
        for v in [0x4154_5452, 0, total, UInt32(start), UInt32(values.count), 0, 0, 0] { attr.u32(v) }
        let info = head.data + [0, 2] + parts.data + Data(count: 34) + attr.data
        return info + [0, 0, 0, UInt8(attributes.count)] + entries + values
    }
}
