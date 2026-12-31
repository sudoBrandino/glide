import CryptoKit
import Darwin
import Foundation

// The exchange of the app and the way back (docs/design/UPDATES.md, "Installing"), without the
// system calls of the Mac app: `UpdateHands` does those (glide-host/UpdateMac.swift).

/// The working folder next to the installed app, `.Glide-update-<uid>`: this user's alone. The new app
/// waits in it; after the exchange, the old one.
public struct UpdateFolder {
    /// The installed app.
    public let app: URL
    public let url: URL
    private let uid: uid_t
    /// Called before each step that changes something (tests stop there).
    public var step: (String) throws -> Void = { _ in }

    public struct Problem: LocalizedError, Equatable {
        public let errorDescription: String?
        public init(_ what: String) { errorDescription = what }
        /// With what errno says.
        public init(errno what: String) { errorDescription = "\(what): \(String(cString: strerror(Darwin.errno)))" }
    }

    /// Off in tests that stop an update hundreds of times: each wait for the disk takes a while.
    public var waitsForDisk = true

    public init(app: URL, uid: uid_t = getuid()) {
        self.app = app
        self.uid = uid
        url = app.deletingLastPathComponent().appendingPathComponent(".Glide-update-\(uid)", isDirectory: true)
    }

    private func file(_ name: String) -> URL { url.appendingPathComponent(name) }
    /// Where the download is unpacked, with nothing else in it.
    public var unpacked: URL { url.appendingPathComponent("new", isDirectory: true) }
    /// The new app; after the exchange, the old one.
    public var other: URL { unpacked.appendingPathComponent("Glide.app", isDirectory: true) }
    public var zip: URL { file("Glide.zip") }

    public var exists: Bool { var st = stat(); return lstat(url.path, &st) == 0 }

    /// A folder, not a link, of this user, and closed to everybody else.
    public var isMine: Bool {
        var st = stat()
        return lstat(url.path, &st) == 0 && st.st_mode & S_IFMT == S_IFDIR && st.st_uid == uid && st.st_mode & 0o077 == 0
    }

    /// An empty folder, in place of one that was left there.
    public func make() throws {
        if exists { try clear() }
        try step("the folder")
        guard mkdir(url.path, 0o700) == 0 else { throw Problem(errno: "the folder for the update") }
        // Whatever the umask is.
        guard chmod(url.path, 0o700) == 0, isMine else { throw Problem("the folder for the update isn’t private") }
        guard mkdir(unpacked.path, 0o700) == 0 else { throw Problem(errno: "the folder for the update") }
    }

    /// Only what is ours: somebody else's folder or link of that name stays, and nothing is updated. The
    /// old app stays, too, until the new one has proved itself.
    public func clear() throws {
        guard exists else { return }
        guard isMine else { throw Problem("\(url.lastPathComponent) belongs to somebody else") }
        if let j = job, j.isOpen, let new = j.newID, Self.id(app) == new, Self.id(other) == j.oldID { throw Problem("the last update isn’t over") }
        try step("clearing")
        try FileManager.default.removeItem(at: url)
    }

    /// A new file, on the disk when this returns.
    public func write(_ data: Data, to target: URL) throws {
        try step(target.lastPathComponent)
        let fd = open(target.path, O_WRONLY | O_CREAT | O_EXCL | O_NOFOLLOW | O_CLOEXEC, 0o600)
        guard fd >= 0 else { throw Problem(errno: target.lastPathComponent) }
        let h = FileHandle(fileDescriptor: fd, closeOnDealloc: true)
        try h.write(contentsOf: data)
        guard fsync(fd) == 0 else { throw Problem(errno: target.lastPathComponent) }
        try h.close()
    }

    // MARK: The note and the list

    public var job: UpdateJob? {
        guard isMine, let d = try? Data(contentsOf: file("job.json")) else { return nil }
        return try? JSONDecoder().decode(UpdateJob.self, from: d)
    }

    /// The whole note or the last one, whenever the computer stops.
    public func note(_ job: UpdateJob) throws {
        let new = file("job.new")
        unlink(new.path)
        try write(JSONEncoder().encode(job), to: new)
        try step("the note")
        guard rename(new.path, file("job.json").path) == 0 else { throw Problem(errno: "the note") }
        flush()
    }

    public func keep(list: Data) throws { try write(list, to: file("list.txt")) }
    public var list: Data? { try? Data(contentsOf: file("list.txt")) }

    // MARK: One helper

    /// Held by the helper as long as it runs. nil: another one has it.
    public func lock() -> Int32? {
        guard isMine else { return nil }
        let fd = open(file("lock").path, O_RDWR | O_CREAT | O_NOFOLLOW | O_CLOEXEC, 0o600)
        guard fd >= 0 else { return nil }
        if flock(fd, LOCK_EX | LOCK_NB) == 0 { return fd }
        close(fd)
        return nil
    }

    /// A helper is at work.
    public var isLocked: Bool {
        guard isMine else { return false }
        let fd = open(file("lock").path, O_RDWR | O_NOFOLLOW | O_CLOEXEC)
        guard fd >= 0 else { return false }
        defer { close(fd) }
        return flock(fd, LOCK_EX | LOCK_NB) != 0
    }

    // MARK: The exchange

    /// The installed app and `other` change places, in one step of the file system: there is a whole
    /// app in its place at every moment.
    public func exchange() throws {
        flush()
        try step("the exchange")
        guard renamex_np(other.path, app.path, UInt32(RENAME_SWAP)) == 0 else { throw Problem(errno: "Glide couldn’t be replaced") }
        flush()
    }

    /// What was written is on the disk, not only in memory.
    public func flush() {
        guard waitsForDisk else { return }
        let fd = open(url.path, O_RDONLY | O_CLOEXEC)
        guard fd >= 0 else { return }
        defer { close(fd) }
        if fsync_volume_np(fd, SYNC_VOLUME_WAIT) != 0 { sync() }
    }

    /// What an app is known by, wherever it is moved. nil: there is none.
    public static func id(_ app: URL) -> UInt64? {
        var st = stat()
        return lstat(app.path, &st) == 0 && st.st_mode & S_IFMT == S_IFDIR ? UInt64(st.st_ino) : nil
    }

    // MARK: What a start of Glide finds

    public enum Found: Equatable {
        case nothing
        /// The helper is at work.
        case helper(UpdateJob?)
        /// The new version runs, but the helper was cut off before it had proved itself, or couldn't put
        /// the old one back: that one, which waits in the folder, does the rest.
        case unproved(UpdateJob)
        /// It is over. The news, if there are any.
        case over(UpdateJob.End?)
    }

    /// `running`: the version that looks.
    public func found(running: String) -> Found {
        guard isMine else { return .nothing }
        if isLocked { return .helper(job) }
        guard let j = job else { return .over(nil) }
        if j.isOpen, running == j.to, Self.id(other) != nil { return .unproved(j) }
        return .over(j.outcome(running: running))
    }
}

/// What the helper needs of the Mac.
public protocol UpdateHands: AnyObject {
    /// `app` is the one that the signed list names, and the one of `job`: list, signature, version.
    func check(_ app: URL, _ folder: UpdateFolder, _ job: UpdateJob) throws
    /// Nothing is missing or changed in the old app.
    func isWhole(_ app: URL) -> Bool
    /// Ends the Glide that runs, the way a person does, and whatever would start it again. False: it doesn't end.
    func quit() -> Bool
    /// Ends it whether it wants to or not.
    func end()
    /// Starts the app in its place, the way it was started before.
    func start()
    /// A Glide runs from that place.
    var runs: Bool { get }
    /// What it answers to `health`.
    func standing() -> UpdateStanding?
    /// Why a viewer couldn't get in, or nil.
    func locked(out s: UpdateStanding) -> String?
    /// Seconds that only rise, and waiting for some.
    var clock: Double { get }
    func wait(_ seconds: Double)
    /// Seconds since 1970.
    var now: UInt64 { get }
    func log(_ line: String)
}

/// The helper's work: exchange, start, prove, and go back if it doesn't run well. It throws only what
/// `UpdateFolder.step` throws where nothing is left to be tidied up (a test that pulls the plug).
public struct UpdateFinish {
    /// How long the new version has to prove itself, how long it must stay after that, and how long it
    /// may be gone before it counts as ended.
    static let prove = 60.0, stay = 5.0, gone = 15.0

    public struct PowerCut: Error { public init() {} }

    let folder: UpdateFolder
    let hands: UpdateHands
    /// The version of the installed app.
    let installed: () -> String?

    public init(_ folder: UpdateFolder, _ hands: UpdateHands, installed: @escaping () -> String?) {
        self.folder = folder; self.hands = hands; self.installed = installed
    }

    public func run() throws {
        guard var job = folder.job else { return hands.log("update: nothing to do") }
        hands.log("update: \(job.from) to \(job.to), \(job.phase.rawValue)")
        switch job.phase {
        case .done, .dropped: return
        case .ready:
            guard installed() == job.from else { return try drop(&job) }
            guard try exchange(&job) else { return }
            hands.start()
        case .proving:
            switch place(job) {
            case .foreign: return try drop(&job)
            case .old: return try finish(&job, "it was stopped half way")
            case .new: if !hands.runs { hands.start() }
            }
        case .back: return try back(&job, job.why ?? "it couldn’t be finished")
        }
        guard let why = proof(job) else {
            guard place(job) == .new else { return try drop(&job) }
            hands.log("update: Glide \(job.to) runs well")
            return try finish(&job, nil)
        }
        try back(&job, why)
    }

    private enum Place { case old, new, foreign }

    /// Whose app is in Glide's place? Somebody may have installed another version, or the same one
    /// again: that is theirs, and no old one is ever put in its place. The new app without a version that
    /// can be read is damaged, not another one.
    private func place(_ job: UpdateJob) -> Place {
        let (id, version) = (UpdateFolder.id(folder.app), installed())
        if version == job.to || version == nil, id != nil, id == job.newID { return .new }
        if version == job.from, id != nil, id == job.oldID { return .old }
        return .foreign
    }

    private func note(_ job: UpdateJob) throws {
        do { try folder.note(job) } catch let e as PowerCut { throw e } catch { hands.log("update: \(error.localizedDescription)") }
    }

    private func finish(_ job: inout UpdateJob, _ why: String?, old: OldGlide? = nil) throws {
        (job.phase, job.why, job.old) = (.done, why, old)
        try note(job)
    }

    private func drop(_ job: inout UpdateJob) throws {
        hands.log("update: another Glide was installed meanwhile; it stays")
        job.phase = .dropped
        try note(job)
        // Not if Glide was removed.
        if installed() != nil, !hands.runs { hands.start() }
    }

    private func exchange(_ job: inout UpdateJob) throws -> Bool {
        guard hands.quit() else {
            hands.log("update: Glide doesn’t end; nothing was changed")
            try finish(&job, "Glide was still running")
            // It may have been told to end, or lost what starts it at login.
            if !hands.runs { hands.start() }
            return false
        }
        do {
            // Nothing that was checked before counts: this is the moment that matters.
            try hands.check(folder.other, folder, job)
            guard installed() == job.from else { try drop(&job); return false }
            (job.oldID, job.newID) = (UpdateFolder.id(folder.app), UpdateFolder.id(folder.other))
            job.phase = .proving
            try folder.note(job)
            try folder.exchange()
            return true
        } catch let e as PowerCut { throw e } catch {
            hands.log("update: not installed: \(error.localizedDescription)")
            try finish(&job, error.localizedDescription)
            hands.start()
            return false
        }
    }

    /// nil: all is as it was, and a viewer can get in.
    private func proof(_ job: UpdateJob) -> String? {
        func wrong() -> String? {
            guard let s = hands.standing() else { return "it doesn’t answer" }
            return s.wrong(before: job.before, version: job.to) ?? (job.before.port == 0 ? nil : hands.locked(out: s))
        }
        let end = hands.clock + Self.prove
        var gone: Double?
        while true {
            guard let why = wrong() else {
                hands.wait(Self.stay)
                // It may be answering somebody else, or launchd just took over from the first start.
                for _ in 0..<10 {
                    if wrong() == nil { return nil }
                    hands.wait(1)
                }
                return wrong()
            }
            if hands.runs { gone = nil } else {
                let since = gone ?? hands.clock
                gone = since
                if hands.clock - since >= Self.gone { return "it ended by itself" }
            }
            if hands.clock >= end { return why }
            hands.wait(0.5)
        }
    }

    /// Until the old app is back in its place, it stays in the folder, and the note says so.
    private func back(_ job: inout UpdateJob, _ why: String) throws {
        switch place(job) {
        case .foreign: return try drop(&job)
        case .old:
            try finish(&job, why)
            if !hands.runs { hands.start() }
            return
        case .new: break
        }
        guard let old = job.oldID, UpdateFolder.id(folder.other) == old, hands.isWhole(folder.other) else {
            hands.log("update: \(why), and the old version is damaged or gone")
            try finish(&job, why, old: .gone)
            if !hands.runs { hands.start() }
            return
        }
        hands.log("update: going back to \(job.from): \(why)")
        (job.phase, job.why, job.old) = (.back, why, .later)
        try note(job)
        hands.end()
        var last = ""
        for i in 0..<20 {
            if i > 0 { hands.wait(0.5) }
            guard place(job) == .new else { return try drop(&job) }
            do {
                try folder.exchange()
                try finish(&job, why)
                return hands.start()
            } catch let e as PowerCut { throw e } catch { last = error.localizedDescription }
        }
        hands.log("update: can’t go back now: \(last)")
        job.tried = hands.now
        try note(job)
        hands.start()
    }
}

/// Connects like a viewer, up to where the host has shown its key (PROTOCOL.md §1.2, message 2), and
/// hangs up. The key's fingerprint; nil: it answered, but refuses this address for a moment (§2.5),
/// which only a working host does.
public enum UpdateKnock {
    public static func knock(_ address: String, port: UInt16, seconds: Int = 5) throws -> String? {
        let place = "\(address):\(port)"
        var info: UnsafeMutablePointer<addrinfo>?
        var hints = addrinfo()
        hints.ai_socktype = SOCK_STREAM
        hints.ai_flags = AI_NUMERICHOST
        guard getaddrinfo(address, String(port), &hints, &info) == 0, let a = info else { throw UpdateFolder.Problem("\(place) isn’t an address") }
        defer { freeaddrinfo(info) }
        let fd = socket(a.pointee.ai_family, SOCK_STREAM, 0)
        guard fd >= 0 else { throw UpdateFolder.Problem(errno: place) }
        defer { close(fd) }
        var noPipe: Int32 = 1
        guard setsockopt(fd, SOL_SOCKET, SO_NOSIGPIPE, &noPipe, socklen_t(MemoryLayout<Int32>.size)) == 0 else {
            throw UpdateFolder.Problem(errno: place)
        }
        var t = timeval(tv_sec: seconds, tv_usec: 0)
        setsockopt(fd, SOL_SOCKET, SO_RCVTIMEO, &t, socklen_t(MemoryLayout<timeval>.size))
        setsockopt(fd, SOL_SOCKET, SO_SNDTIMEO, &t, socklen_t(MemoryLayout<timeval>.size))
        guard connect(fd, a.pointee.ai_addr, a.pointee.ai_addrlen) == 0 else { throw UpdateFolder.Problem(errno: place) }
        // Both revisions share one budget, including all partial reads and writes.
        let until = DispatchTime.now() + .seconds(seconds)
        func limit(_ option: Int32) throws {
            let now = DispatchTime.now().uptimeNanoseconds
            guard now < until.uptimeNanoseconds else { throw UpdateFolder.Problem("\(place) timed out") }
            let us = max(1, (until.uptimeNanoseconds - now) / 1000)
            var remaining = timeval(tv_sec: Int(us / 1_000_000), tv_usec: Int32(us % 1_000_000))
            guard setsockopt(fd, SOL_SOCKET, option, &remaining, socklen_t(MemoryLayout<timeval>.size)) == 0 else {
                throw UpdateFolder.Problem(errno: place)
            }
        }
        func write(_ bytes: Data) throws {
            try bytes.withUnsafeBytes { (raw: UnsafeRawBufferPointer) in
                var offset = 0
                while offset < raw.count {
                    try limit(SO_SNDTIMEO)
                    let sent = send(fd, raw.baseAddress!.advanced(by: offset), raw.count - offset, 0)
                    guard sent > 0 else { throw UpdateFolder.Problem(errno: place) }
                    offset += sent
                }
            }
        }
        func read(_ n: Int) throws -> Data {
            var out = Data(), buf = [UInt8](repeating: 0, count: n)
            while out.count < n {
                try limit(SO_RCVTIMEO)
                let got = recv(fd, &buf, n - out.count, 0)
                guard got > 0 else { throw UpdateFolder.Problem("\(place) didn’t answer like Glide") }
                out.append(contentsOf: buf[..<got])
            }
            return out
        }
        let viewer = GlideHandshake.Viewer(identity: Curve25519.KeyAgreement.PrivateKey(), name: "")
        try write(viewer.firstFlight())
        do {
            if let first = try viewer.readSelection(read(GlideHandshake.hostPreambleSize)) { try write(first) }
            guard let version = viewer.selectedVersion else { throw GlideHandshake.HandshakeError.versionMismatch }
            let len = try read(2)
            let n = Int(len[0]) | Int(len[1]) << 8
            try GlideHandshake.FrameSize.second(version).check(n)
            return GlideHandshake.fingerprint(try viewer.readMsg2(read(n), preambleVersion: version).key)
        } catch GlideHandshake.HandshakeError.status(_, GlideHandshake.statusRateLimited) { return nil }
    }

    /// Why nobody could get in, or nil.
    public static func locked(out s: UpdateStanding) -> String? {
        do {
            let key = try knock(s.address ?? "127.0.0.1", port: s.port)
            return key == nil || key == s.key ? nil : "another host answers there"
        } catch { return (error as? LocalizedError)?.errorDescription ?? "\(error)" }
    }
}
