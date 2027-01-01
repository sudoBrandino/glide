import AppKit
import CryptoKit
import Foundation
import GlideCore
import Network

extension ViewerFiles {
    /// The transfers of the connection `ch`. What is urgent goes first: a chunk is only sent while next to
    /// nothing else waits for the network.
    static func over(_ ch: SecureChannel, peer: String, permissions: CloudPermissions? = nil, kept: KeptTransfers, onlyWanted: Bool = false, paste: FilePaste? = nil, keptClips: KeptClips? = nil) -> ViewerFiles {
        let settings = HostFileConfig(HostConfig.load().files)  // this Mac's download folder and limits
        var backlog = LinkBacklog(targetUs: 50_000)
        var o = ViewerFiles.Options(downloadDir: settings.downloadDir, limits: settings.limits, peer: peer, permissions: permissions, kept: kept)
        o.onlyWanted = onlyWanted
        o.paste = paste
        o.keptClips = keptClips
        return ViewerFiles(o,
                           send: { [weak ch] m, onSent in
                               guard let ch else { onSent?(); return }
                               ch.send(ClientMessage.file(m).encoded, completion: onSent.map { f in { _ in f() } })
                           },
                           canSendBulk: { [weak ch] in
                               guard let ch else { return false }
                               let unacked = ch.socketUnackedBytes, inFlight = ch.bytesInFlight
                               backlog.sample(nowUs: hostTimeMicros(), processedTotal: ch.bytesProcessedTotal, unacked: unacked)
                               return !backlog.backedUp(pending: unacked + inFlight)
                           })
    }

    /// Recent Transfers, and a notification for files that arrived.
    static func record(_ n: Notice, from name: String) {
        switch n {
        case let .received(files, bytes, items):
            HostStatus.shared.addTransfer(.init(incoming: true, files: files, bytes: bytes, items: items, ok: true, text: nil, date: Date()))
            HostNotifier.shared.received(files: files, bytes: bytes, items: items, from: name)
        case let .sent(files, bytes):
            HostStatus.shared.addTransfer(.init(incoming: false, files: files, bytes: bytes, items: [], ok: true, text: nil, date: Date()))
        case let .failed(why):
            HostStatus.shared.addTransfer(.init(incoming: false, files: 0, bytes: 0, items: [], ok: false, text: why, date: Date()))
        case .started, .info, .paused, .goesOn: break
        }
    }
}

/// A connection to a paired computer for its files only: no picture, sound or input, and the screen session that may
/// run beside it isn't touched (PROTOCOL.md §15.1). Away from home it goes through the meeting point, like that one. It never pairs. Main thread, except where it says otherwise.
final class FilesLink {
    enum State: Equatable {
        case connecting
        case open
        /// The connection is gone or didn't come about. It is tried again.
        case waiting(String)
        /// Not tried again by itself.
        case stopped(String)
    }

    private(set) var state = State.connecting { didSet { if state != oldValue { onState(state) } } }
    var onState: (State) -> Void = { _ in }
    var onFolder: (FolderMessage) -> Void = { _ in }
    var onNotice: (ViewerFiles.Notice) -> Void = { _ in }
    /// While a connection is there. Set on the main thread, read on any.
    private(set) var files: ViewerFiles? {
        get { filesLock.withLock { filesValue } }
        set { filesLock.withLock { filesValue = newValue } }
    }
    private let filesLock = NSLock()
    private var filesValue: ViewerFiles?
    let kept = KeptTransfers()
    /// Files are on their way, or wait for the connection to come back, which they don't do for longer than
    /// `KeptTransfers.keepFor`. Any thread.
    var moves: Bool { files?.moves == true || !kept.isEmpty }

    /// The host lets a connection go after 60 s of silence, and this end a host that doesn't answer.
    private static let pingEvery: TimeInterval = 5, dead: TimeInterval = 20

    private let target: ViewerTarget
    private let label: String
    private let identity: Curve25519.KeyAgreement.PrivateKey
    private let candidates: () -> [ViewerTarget]
    private let net = DispatchQueue(label: "glide.viewer.files", qos: .userInitiated)
    private var channel: SecureChannel?
    /// Events of an earlier attempt don't count.
    private var attempt = 0
    private var dial: [ViewerTarget] = [], at = 0, saved = 0
    private var savedFailure: (() -> Void)?
    private var backoff = ReconnectBackoff()
    private var timer: DispatchWorkItem?
    private var ping: Timer?
    // The direct way (`DirectWay`), as in `ViewerSession`.
    private var race: WayRace?
    private var noWay: Set<String> = [], usualOnly = false, direct = false
    private var usualFailure: (() -> Void)?
    private var greeted = false, helloSent = false
    private let lastPong = Stamp()
    private var policy: NSObjectProtocol?

    // From anywhere (docs/design/AWAY.md), as in `ViewerSession`.
    private final class AwayTry {
        let link: AwayLink, learned: Bool, host: Data
        var call: AwayCall?, start: DispatchWorkItem?
        /// The address didn't work: whether a computer was there and refused, and how to report it.
        var home: (answered: Bool, report: () -> Void)?
        var failed: AwayNoCall?
        init(link: AwayLink, learned: Bool, host: Data) { (self.link, self.learned, self.host) = (link, learned, host) }
    }
    private var away: AwayTry?
    private var awayRests = AwayRests()
    /// The present attempt goes through the server, or directly by way of it.
    private var fromAway = false
    /// Later than a session with a screen that connects at the same moment: a computer lets go of a call that
    /// hasn't begun when the same viewer calls again.
    private static let awayAfter = AwayRests.headStart + 0.8
    private let sockets: CloudWebSocketFactory
    private static var awayFile: URL { ViewerPaths.directory.appendingPathComponent(AwaySettings.file) }
    private static var uptime: Double { ProcessInfo.processInfo.systemUptime }

    /// Written on `net`, read on the main thread.
    private final class Stamp: @unchecked Sendable {
        private let lock = NSLock()
        private var t: TimeInterval = 0
        func now() { lock.withLock { t = ProcessInfo.processInfo.systemUptime } }
        var age: TimeInterval { ProcessInfo.processInfo.systemUptime - lock.withLock { t } }
    }

    /// Used on `net` only: nothing but an answer to our hello is listened to first.
    private final class Door: @unchecked Sendable { var helloSent = false, open = false }
    private var door = Door()

    init(target: ViewerTarget, label: String, identity: Curve25519.KeyAgreement.PrivateKey, candidates: (() -> [ViewerTarget])?, sockets: @escaping CloudWebSocketFactory = AwayLine.sockets) {
        self.sockets = sockets
        self.target = target; self.label = label; self.identity = identity; self.candidates = candidates ?? { [] }
        kept.onOver = { [weak self] _ in
            let n = ViewerFiles.Notice.failed("File transfer interrupted: connection lost")
            ViewerFiles.record(n, from: label)
            DispatchQueue.main.async { self?.onNotice(n) }
        }
        policy = NotificationCenter.default.addObserver(forName: ManagedViewer.changed, object: nil, queue: .main) { [weak self] _ in self?.recheck() }
    }

    deinit { policy.map(NotificationCenter.default.removeObserver) }

    func start() {
        backoff.reset()
        connect()
    }

    /// On purpose: nothing goes on later, and no half file stays. `done` once that is so.
    func end(_ done: (() -> Void)? = nil) {
        cancelAway()
        endRace()
        drop(lost: false, done)
        kept.forget()
        state = .stopped("")
    }

    /// Why this Mac exchanges no files now: the organization's policy (ENTERPRISE.md §6.7) or the person's own setting.
    private var turnedOff: String? {
        if let why = ManagedViewer.shared.lanBlockedReason { return "LAN connections are \(why)." }
        if (try? ViewerStore.load())?.files == false { return "Exchanging files is turned off in this Mac's Glide settings." }
        return nil
    }

    /// The policy or a setting may have changed. What is no longer allowed ends at once, with everything on its way.
    func recheck() {
        if case .stopped = state { return }
        guard let why = turnedOff else { return }
        stop(why)
        kept.forget()
    }

    /// To the connection that is there now, and never to a later one. The closure can be called on any thread.
    var sender: (FolderMessage) -> Void {
        guard state == .open, let ch = channel else { return { _ in } }
        return { [weak ch] m in ch?.send(ClientMessage.folder(m).encoded) }
    }

    // MARK: Connecting

    private func connect() {
        cancelAway()
        fromAway = false
        endRace()
        drop(lost: true)
        if let why = turnedOff {
            stop(why)
            kept.forget()
            return
        }
        let config = try? ViewerStore.load()
        guard let config, let pin = config.pinnedHosts[target.pinKey], let key = pin.keyData else {
            return stop("This Mac isn't paired with \(label) yet. Connect to it once first.")
        }
        (dial, saved) = FindAgain.candidates(candidates(), target: target, pin: pin, others: config.otherAddresses(of: target), skipBefore: false)
        savedFailure = nil
        state = .connecting
        prepareAway(key, learned: pin.away)
        guard startRace(config, key) else { return dial(0) }
        after(DirectWay.headStart, attempt) { $0.dial(0) }
    }

    /// False if no direct way is known from here.
    private func startRace(_ config: ViewerConfig, _ key: Data) -> Bool {
        let ways = usualOnly ? [] : DirectWay.ways(to: target, first: dial.first, in: config, networks: Wake.networks()).filter { !noWay.contains($0.target.pinKey) }
        guard !ways.isEmpty else { return false }
        let r = WayRace(ways.map { WayRace.Lane($0) }, queue: net, identity: identity, name: Host.current().localizedName ?? "Mac", pin: key,
                        proofs: .viewer(target, at: ViewerPaths.config, log: viewerLog), log: { viewerLog("files: \($0)") })
        race = r
        r.onFailed = { [weak self] w in DispatchQueue.main.async { _ = self?.noWay.insert(w.target.pinKey) } }
        net.async { [weak self] in
            r.start(won: { w in
                DispatchQueue.main.async {
                    guard let self, self.race === r else { return w.channel.close() }
                    self.take(w)
                }
            }, lost: {
                DispatchQueue.main.async {
                    guard let self, self.race === r else { return }
                    self.race = nil
                    guard let report = self.usualFailure else { return }
                    self.usualFailure = nil
                    self.noWay = []
                    report()
                }
            })
        }
        return true
    }

    private func endRace() {
        if let race { net.async { race.cancel() } }
        race = nil
        usualFailure = nil
    }

    /// Goes on over a way that has proved the pinned key.
    private func take(_ w: WayRace.Winner) {
        endRace()
        cancelAway()
        drop(lost: true)
        (dial, at, saved, savedFailure, direct) = ([], 0, 0, nil, true)
        let now = attempt
        attach(w.channel, now)
        waitForHello(w.channel, now, other: false)
        net.async { [weak self] in w.finish { r in DispatchQueue.main.async { self?.shaken(now, r) } } }
    }

    /// The usual way didn't work. True while a direct one still may; `report` says why if that fails, too.
    private func waitsForDirect(orElse report: @escaping () -> Void) -> Bool {
        guard race != nil, state == .connecting else { return false }
        drop(lost: true)
        usualFailure = report
        return true
    }

    private func prepareAway(_ host: Data, learned: String?) {
        guard !ManagedViewer.shared.isManaged, let server = AwayRests.server(own: .current(Self.awayFile), learned: learned) else { return }
        let t = AwayTry(link: server.link, learned: server.learned, host: host)
        away = t
        guard awayRests.mayCall(t.link, now: Self.uptime) else {
            t.failed = awayRests.last
            return
        }
        let w = DispatchWorkItem { [weak self] in
            guard let self, self.away === t else { return }
            t.call = AwayCall(t.link, own: self.identity, host: t.host, factory: self.sockets) { [weak self] r in
                DispatchQueue.main.async {
                    if let self, self.away === t { return self.awayCame(t, r) }
                    if case let .success(c) = r { c.close() }
                }
            }
        }
        t.start = w
        DispatchQueue.main.asyncAfter(deadline: .now() + Self.awayAfter, execute: w)
    }

    private func cancelAway() {
        away?.start?.cancel()
        away?.call?.cancel()
        away = nil
    }

    private func awayCame(_ t: AwayTry, _ r: Result<AwayCarrier, AwayNoCall>) {
        switch r {
        case let .failure(e):
            t.failed = e
            awayRests.failed(e, now: Self.uptime)
            settleAway(t)
        case let .success(c):
            // The address hasn't proven to be this computer by now.
            away = nil
            endRace()
            drop(lost: true)
            (dial, at, saved, savedFailure, fromAway) = ([], 0, 0, nil, true)
            let now = attempt, name = label
            // Turned off here, or another server: also this connection ends.
            let was = AwaySettings.current(Self.awayFile)
            c.end(when: { AwaySettings.current(Self.awayFile).ends(was) })
            after(10, now) { $0.failed(now, "Timed out connecting to \(name)", other: false) }
            c.connect(sessionQueue: net) { [weak self] conn in
                DispatchQueue.main.async {
                    guard let self, self.attempt == now, self.state == .connecting else {
                        conn?.cancel()
                        return c.close()
                    }
                    guard let conn else { return self.failed(now, "Can't connect to \(name): no local connection", other: false) }
                    self.attach(conn, now)
                    conn.stateUpdateHandler = { [weak self] st in
                        switch st {
                        case .failed, .cancelled: DispatchQueue.main.async { self?.closed(now, nil) }
                        default: break
                        }
                    }
                    self.connected(now)
                }
            }
        }
    }

    /// The address didn't work. True while the server may still help; the attempt then goes on.
    private func waitsForAway(_ why: String, answered: Bool, orElse report: @escaping () -> Void) -> Bool {
        guard let t = away, t.home == nil, state == .connecting else { return false }
        viewerLog("files: \(why); \(t.failed == nil ? "trying from anywhere" : "not reachable from anywhere either")")
        t.home = (answered, report)
        drop(lost: true)
        settleAway(t)
        return true
    }

    /// Both ways failed: says what helps most.
    private func settleAway(_ t: AwayTry) {
        guard away === t, let h = t.home, let why = t.failed else { return }
        away = nil
        if AwayRests.homeSaysMore(answered: h.answered, learned: t.learned, away: why) { return h.report() }
        failed(attempt, "Can't reach \(label) at its address or through the server: \(why)", other: false)
    }

    private func dial(_ i: Int) {
        drop(lost: true)
        at = i
        let now = attempt, to = dial[i], name = label
        guard let port = NWEndpoint.Port(rawValue: to.port) else { return stop("Bad port \(to.port)") }
        let conn = NWConnection(host: NWEndpoint.Host(to.host), port: port, using: SecureChannel.tcpParameters())
        attach(conn, now)
        conn.stateUpdateHandler = { [weak self] st in
            switch st {
            case .ready: DispatchQueue.main.async { self?.connected(now) }
            case let .failed(e), let .waiting(e): DispatchQueue.main.async { self?.failed(now, "Can't reach \(name) (\(e))", other: true) }
            default: break
            }
        }
        after(dial.count > 1 ? 4 : 10, now) { $0.failed(now, "Timed out connecting to \(name)", other: true) }
        conn.start(queue: net)
    }

    private func attach(_ conn: NWConnection, _ now: Int) {
        let ch = SecureChannel(connection: conn, queue: net)
        ch.maxRecordBytes = SecureChannel.preAuthMaxRecord
        attach(ch, now)
    }

    private func attach(_ ch: SecureChannel, _ now: Int) {
        greeted = false; helloSent = false
        channel = ch
        let door = Door()
        self.door = door
        let f = ViewerFiles.over(ch, peer: label, kept: kept, onlyWanted: true), name = label
        f.onLog = { viewerLog("files: \($0)") }
        f.onNotice = { [weak self] n in
            ViewerFiles.record(n, from: name)
            DispatchQueue.main.async { self?.onNotice(n) }
        }
        files = f
        ch.onMessage = { [weak self, weak ch] d in if let ch { self?.received(d, now, ch, door, f) } }
        ch.onClose = { [weak self] e in DispatchQueue.main.async { self?.closed(now, e) } }
    }

    private func after(_ s: TimeInterval, _ now: Int, _ f: @escaping (FilesLink) -> Void) {
        timer?.cancel()
        let w = DispatchWorkItem { [weak self] in if let self, self.attempt == now { f(self) } }
        timer = w
        DispatchQueue.main.asyncAfter(deadline: .now() + s, execute: w)
    }

    private func waitForHello(_ ch: SecureChannel, _ now: Int, other: Bool) {
        timer?.cancel()
        let w = DispatchWorkItem { [weak self, weak ch] in
            guard let self, self.attempt == now, let ch else { return }
            let answered = ch.hostAnswered
            self.failed(now, answered ? SecureChannel.slowConnection(self.label) : "\(self.label) doesn't answer",
                        other: other, answered: answered)
        }
        timer = w
        ch.scheduleViewerTimeout(on: .main, w)
    }

    private func connected(_ now: Int) {
        guard now == attempt, state == .connecting, let ch = channel else { return }
        waitForHello(ch, now, other: true)
        guard let pin = (try? ViewerStore.load())?.pinnedKey(for: target) else { return stop("This Mac isn't paired with \(label) any more.") }
        ch.performHandshake(identity: identity, proofs: .viewer(target, at: ViewerPaths.config, log: viewerLog),
                            name: Host.current().localizedName ?? "Mac", pinned: pin, requestPairing: false, requireOpenPairingWindow: true) { [weak self] r in
            DispatchQueue.main.async { self?.shaken(now, r) }
        }
    }

    private func shaken(_ now: Int, _ r: Result<SecureChannel.ViewerConnected, Error>) {
        guard now == attempt, let ch = channel else { return }
        switch r {
        case let .success(c):
            cancelAway()  // this is the computer
            endRace()
            // A computer that wants to pair doesn't know this Mac. That needs the person, in a normal session.
            guard !c.pairing else { return stop(ViewerStatusText.authResult(.unknownViewer, host: label, type: .unknown)) }
            let hello = ClientMessage.filesHello(version: 2, flags: 0, name: Host.current().localizedName ?? "Mac").encoded, door = door
            helloSent = true
            net.async { door.helloSent = true; ch.send(hello) }
            ch.startReceiving()
        case let .failure(e):
            if SecureChannel.viewerTimedOut(e) { return failed(now, SecureChannel.slowConnection(label), other: !direct, answered: true) }
            if let reason = SessionProofs.signingFailure(e) {
                endRace()
                cancelAway()
                return failed(now, reason, other: false)
            }
            switch e {
            case let SecureChannel.ViewerFailure.hostKeyChanged(_, presented):
                // Often another computer that got the address.
                let text = ViewerStatusText.hostKeyChanged(host: target.display, presented: presented, type: .unknown)
                let report = { [weak self] in
                    guard let self else { return }
                    let last = { [weak self] in
                        guard let self, !self.waitsForAway(text, answered: true, orElse: { [weak self] in self?.stop(text) }) else { return }
                        self.stop(text)
                    }
                    if !self.waitsForDirect(orElse: last) { last() }
                }
                if !tryNext(orElse: report) { report() }
            case let GlideHandshake.HandshakeError.status(version, st):
                let text = ViewerStatusText.refused(status: st, version: version, host: label)
                st == GlideHandshake.statusUnsupportedVersion ? stop(text) : failed(now, text, other: false, answered: true)
            default: failed(now, "\(label) didn't accept the connection (\(e))", other: true)
            }
        }
    }

    /// On `net`.
    private func received(_ d: Data, _ now: Int, _ ch: SecureChannel, _ door: Door, _ files: ViewerFiles) {
        guard let m = try? HostMessage.decode(d, proofRefusal: ch.proofRefusal) else { return }
        switch m {
        case let .serverHello(_, name, _):
            guard door.helloSent, !door.open else { return ch.close() }
            ch.showSessionIdentity(files: true)
            door.open = true
            if let revision = ch.handshakeVersion { viewerLog("viewer handshake v\(revision)") }
            ch.maxRecordBytes = RecordCipher.maxRecord
            lastPong.now()
            DispatchQueue.main.async { [weak self] in self?.greeted(now, CloudText.deviceName(name)) }
        case let .authResult(code): DispatchQueue.main.async { [weak self] in self?.refused(now, code) }
        case .pong: lastPong.now()
        case let .file(f):
            guard door.open else { return }
            files.handle(f)
            if case .caps = f { DispatchQueue.main.async { [weak self] in self?.ready(now) } }
        case let .folder(f):
            if case let .result(0, status, detail, _) = f {
                let why = LogText.oneLine(detail, max: 300)
                DispatchQueue.main.async { [weak self] in self?.notNow(now, status, why) }
            } else if door.open {
                files.heard(f)  // not by way of the main thread: the offer can be the next message
                DispatchQueue.main.async { [weak self] in if let self, self.attempt == now { self.onFolder(f) } }
            }
        default: break
        }
    }

    private func greeted(_ now: Int, _ name: String) {
        guard now == attempt, let key = (try? ViewerStore.load())?.pinnedKey(for: target) else { return }
        greeted = true
        if fromAway { awayRests.worked() }
        files?.identify(FilePeer(key: key))
        viewerLog("files: connected to \(label) for its files\(fromAway ? ", from anywhere" : "")")
        ping = Timer.scheduledTimer(withTimeInterval: Self.pingEvery, repeats: true) { [weak self] _ in self?.sendPing() }
        sendPing()
    }

    private func sendPing() {
        guard lastPong.age < Self.dead else { return failed(attempt, "\(label) doesn't answer any more", other: false) }
        channel?.send(ClientMessage.ping(clientTimeUs: hostTimeMicros()).encoded)
    }

    private func ready(_ now: Int) {
        guard now == attempt, state != .open else { return }
        guard files?.state?.shows == true else { return stop("\(label) doesn't show its files to this Mac.") }
        timer?.cancel()
        backoff.reset()
        state = .open
    }

    // MARK: Not connecting

    private func refused(_ now: Int, _ code: AuthCode) {
        guard now == attempt else { return }
        let text = ViewerStatusText.authResult(code, host: label, type: .unknown)
        code == .busy ? failed(now, text, other: false) : stop(text)
    }

    /// The host says why it shows no files.
    private func notNow(_ now: Int, _ status: UInt8, _ detail: String) {
        guard now == attempt else { return }
        let why = detail.isEmpty ? FileStatus.text(status) : detail
        let text = status == FileStatus.cancelled ? "Someone at \(label) closed its files." : "\(label) doesn't show its files: \(why)"
        status == FileStatus.later || status == FileStatus.busy ? failed(now, text, other: false) : stop(text)
    }

    private func closed(_ now: Int, _ e: Error?) {
        guard now == attempt else { return }
        if SecureChannel.viewerTimedOut(e) { return failed(now, SecureChannel.slowConnection(label), other: !direct, answered: true) }
        // It let us in, and left at a message that it doesn't know (§15.1). One that can be called from anywhere knows it.
        if state == .connecting, helloSent, !greeted, !fromAway {
            return stop("\(label) closed the connection. Its files need a newer Glide there.")
        }
        failed(now, state == .open ? "Connection to \(label) lost" : "\(label) closed the connection", other: false)
    }

    /// `other`: another of its addresses may work. `answered`: a computer was there and refused.
    private func failed(_ now: Int, _ why: String, other: Bool, answered: Bool = false) {
        guard now == attempt else { return }
        if fromAway, !greeted, state == .connecting { awayRests.failed(.failed(why), now: Self.uptime) }
        if direct, !greeted { usualOnly = true }
        let giveUp = { [weak self] in
            guard let self else { return }
            self.drop(lost: true)
            let s = self.backoff.next()
            viewerLog("files: \(why); trying again in \(s) s")
            self.state = .waiting(why)
            self.after(s, self.attempt) { $0.connect() }
        }
        let report = { [weak self] in
            guard let self else { return }
            let last = { [weak self] in
                guard let self, !self.waitsForAway(why, answered: answered, orElse: giveUp) else { return }
                giveUp()
            }
            if !self.waitsForDirect(orElse: last) { last() }
        }
        if !(other && state == .connecting && tryNext(orElse: report)) { report() }
    }

    /// The next address. The saved one's failure is what gets reported, once none is left (like `ViewerSession`).
    private func tryNext(orElse report: @escaping () -> Void) -> Bool {
        if at == saved { savedFailure = report }
        guard at + 1 < dial.count else {
            guard let f = savedFailure, at > saved else { return false }
            savedFailure = nil
            f()
            return true
        }
        dial(at + 1)
        return true
    }

    private func stop(_ why: String) {
        cancelAway()
        endRace()
        drop(lost: false)
        viewerLog("files: \(why)")
        state = .stopped(why)
    }

    private func drop(lost: Bool, _ done: (() -> Void)? = nil) {
        if let files { files.stop(lost: lost, done) } else { done?() }
        files = nil
        attempt += 1
        timer?.cancel(); timer = nil
        ping?.invalidate(); ping = nil
        channel?.onClose = nil
        channel?.close()
        channel = nil
        direct = false
    }
}
