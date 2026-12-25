import CryptoKit
import Foundation

/// What the agent has to say, for the settings page.
public enum AwayReach: Equatable, Sendable {
    /// No server.
    case off
    /// A server is set, but nobody is paired or connections are off.
    case notNeeded
    case connecting
    /// Paired computers can call.
    case ready
    /// Tries again by itself.
    case failed(AwayNoLine)

    /// nil = no server.
    public var text: String? {
        switch self {
        case .off: return nil
        case .notNeeded: return "It is used once a computer is paired."
        case .connecting: return "Connecting to the server…"
        case .ready: return "Paired computers can reach this one from anywhere."
        case let .failed(e): return "Not reachable from anywhere right now: \(e)."
        }
    }
}

/// So many at once, and then so many per second.
struct AwayAllowance {
    private(set) var left: Double
    private var at: Double

    init(_ now: Double, most: Double) { (left, at) = (most, now) }
    mutating func take(_ now: Double, most: Double, perSecond: Double) -> Bool {
        left = min(most, left + max(0, now - at) * perSecond)
        at = now
        guard left >= 1 else { return false }
        left -= 1
        return true
    }
}

/// Which rings are opened and answered: the server isn't trusted, and may repeat or invent them.
/// Times in seconds.
public struct AwayDoorman {
    private static let remembered = 256, ringsAMinute = 60.0, answers = 6.0, answerEvery = 5.0
    private var opened: AwayAllowance
    private var answered: [Data: AwayAllowance] = [:]
    private var seen: [Data] = []

    public init(_ now: Double) { opened = AwayAllowance(now, most: Self.ringsAMinute) }

    /// The ring's random number, if this ring gets an answer. The viewer's own share comes first, so that one
    /// viewer can't use up what all have together.
    public mutating func ring(_ now: Double, viewer: Data, _ pair: AwayPair, box: Data, _ sealed: Data) -> Data? {
        guard answered[viewer, default: AwayAllowance(now, most: Self.answers)].take(now, most: Self.answers, perSecond: 1 / Self.answerEvery),
              opened.take(now, most: Self.ringsAMinute, perSecond: Self.ringsAMinute / 60),
              let nV = pair.openRing(box: box, sealed), !seen.contains(nV) else { return nil }
        if seen.count == Self.remembered { seen.removeFirst() }
        seen.append(nV)
        return nV
    }
}

/// The host's side: waits at the meeting point for its paired viewers' calls (docs/AWAY_PROTOCOL.md §5).
public final class AwayHost: @unchecked Sendable {
    /// What the app does for the agent. Called on the agent's queue.
    public struct Hooks {
        /// The server in use, asked every few seconds.
        public var link: () -> AwayLink?
        /// The paired viewers' keys, while connections are accepted; empty otherwise.
        public var viewers: () -> [Data]
        /// A viewer (its key) has called: run its session over the carrier's connection. Must not wait.
        public var session: (AwayCarrier, Data) -> Void
        public var changed: (AwayReach) -> Void
        /// For the log.
        public var log: (String) -> Void

        public init(link: @escaping () -> AwayLink?, viewers: @escaping () -> [Data], session: @escaping (AwayCarrier, Data) -> Void,
                    changed: @escaping (AwayReach) -> Void, log: @escaping (String) -> Void) {
            (self.link, self.viewers, self.session, self.changed, self.log) = (link, viewers, session, changed, log)
        }
    }

    private static let every: TimeInterval = 5, longestWait: TimeInterval = 60
    /// The link's key is wrong: that only changes when somebody changes the server.
    private static let keyWait: TimeInterval = 300
    private static let maxTunnels = 4, maxNotAwake = 2
    /// Of one viewer, so that others always find a place.
    private static let maxEach = 3

    private let queue = DispatchQueue(label: "glide.away.host", qos: .userInteractive)
    private let own: Curve25519.KeyAgreement.PrivateKey
    private let hooks: Hooks, factory: CloudWebSocketFactory
    private var reach = AwayReach.off
    private var doorman: AwayDoorman
    private var tunnels: [(viewer: Data, link: AwayLink, carrier: AwayCarrier)] = []

    private var link: AwayLink?
    private var line: AwayLine?
    private var viewers: [Data] = []
    /// The pair secrets are kept: each costs a key agreement. nil = a key that can't be used.
    private var pairs: [Data: AwayPair?] = [:]
    /// Where this host waits: one box for each paired viewer.
    private var boxes: [Data: (viewer: Data, pair: AwayPair)] = [:]
    private var wait: TimeInterval = 1
    private var since = 0.0
    /// Not before this time.
    private var nextTry = 0.0
    private var stopped = false
    private var turn = 0

    public init(own: Curve25519.KeyAgreement.PrivateKey, hooks: Hooks, factory: @escaping CloudWebSocketFactory = AwayLine.sockets) {
        (self.own, self.hooks, self.factory) = (own, hooks, factory)
        doorman = AwayDoorman(Self.now())
        // Strong: the agent lives until `stop`.
        queue.async { self.look() }
    }

    private static func now() -> Double { Double(DispatchTime.now().uptimeNanoseconds) / 1e9 }

    /// Something that the hooks say may have changed: asks now. Calls through a server that isn't used any more end.
    public func check() { queue.async { self.look() } }
    /// Sessions that run go on.
    public func stop() {
        queue.async {
            self.stopped = true
            self.hangUp()
            self.nowIs(.off)
        }
    }

    private func nowIs(_ r: AwayReach) {
        guard r != reach else { return }
        reach = r
        hooks.changed(r)
    }

    private func checkIn(_ seconds: TimeInterval) {
        turn += 1
        let this = turn
        queue.asyncAfter(deadline: .now() + seconds) { [weak self] in
            if let self, self.turn == this { self.look() }
        }
    }

    private func hangUp() {
        line?.onGone = nil
        line?.closeAfterTheRest()
        line = nil
        link = nil
    }

    /// Looks at everything that may have changed, and connects if that is due.
    private func look() {
        guard !stopped else { return }
        let new = hooks.link()
        // Also those that run directly between the two.
        tunnels.removeAll(where: \.carrier.isOver)
        for t in tunnels where t.link != new {
            hooks.log("away: \(t.link.name) isn't used any more; the connection from there ends")
            t.carrier.end()  // now, while the way through the server is there to say goodbye
        }
        tunnels.removeAll { $0.link != new }
        let keys = new == nil ? [] : hooks.viewers()
        if new != link || keys.isEmpty {
            if link != nil || new != nil && nextTry > 0 { (wait, nextTry) = (1, 0) }
            hangUp()
        }
        guard let new, !keys.isEmpty else {
            nowIs(new == nil ? .off : .notNeeded)
            return checkIn(Self.every)
        }
        if line != nil {
            if keys != viewers { open(keys, at: new) }
            return checkIn(Self.every)
        }
        let left = nextTry - Self.now()
        guard left <= 0 else { return checkIn(min(left, Self.every)) }
        connect(new, keys)
        checkIn(Self.every)
    }

    private func open(_ keys: [Data], at link: AwayLink) {
        viewers = keys
        pairs = pairs.filter { keys.contains($0.key) }
        boxes = [:]
        for k in keys.prefix(AwayWire.maxBoxes) {
            let pair = pairs[k] ?? AwayPair(host: own, viewer: k)
            pairs[k] = .some(pair)
            if let pair { boxes[pair.box(at: link.origin)] = (k, pair) }
        }
        if reach == .ready { line?.wait(in: Array(boxes.keys)) }
    }

    private func connect(_ link: AwayLink, _ keys: [Data]) {
        self.link = link
        if case .failed = reach {} else { nowIs(.connecting) }
        since = Self.now()
        let l = AwayLine.open(link, queue: queue, factory: factory) { [weak self] r in
            guard let self, !self.stopped, self.link == link else { return }
            switch r {
            case let .failure(e): self.failed(e)
            case let .success(l):
                self.hooks.log("away: waiting for paired computers at \(link.name)")
                self.nowIs(.ready)
                l.wait(in: Array(self.boxes.keys))
            }
        }
        l.onRing = { [weak self, weak l] call, box, sealed in if let l { self?.ring(link, l, call, box, sealed) } }
        l.onGone = { [weak self] in
            // Before the welcome, `open` says more.
            if let self, self.reach == .ready { self.failed(.network("the connection ended")) }
        }
        line = l
        open(keys, at: link)
    }

    private func failed(_ why: AwayNoLine) {
        guard !stopped, let link else { return }
        line = nil
        let now = Self.now()
        if now - since > 2 * Self.longestWait { wait = 1 }
        if reach != .failed(why) { hooks.log("away: \(link.name): \(why); trying again") }
        // Not all computers at the same moment after the server was restarted.
        nextTry = now + (why == .key ? Self.keyWait : wait) * .random(in: 0.8...1.2)
        wait = min(wait * 2, Self.longestWait)
        nowIs(.failed(why))
        checkIn(min(nextTry - now, Self.every))
    }

    private func ring(_ link: AwayLink, _ line: AwayLine, _ call: UInt32, _ box: Data, _ sealed: Data) {
        guard let (viewer, pair) = boxes[box], let nV = doorman.ring(Self.now(), viewer: viewer, pair, box: box, sealed) else { return line.refuse(call) }
        func say(_ s: AwayPair.Status, _ nH: Data = Data()) { line.answer(call, pair.sealAnswer(box: box, viewer: nV, s, host: nH)) }
        func no(_ s: AwayPair.Status) { say(s); line.refuse(call) }
        tunnels.removeAll(where: \.carrier.isOver)
        // Who calls again has given up the call that still waits.
        for t in tunnels where t.viewer == viewer && !t.carrier.isAwake { t.carrier.close() }
        tunnels.removeAll { $0.viewer == viewer && !$0.carrier.isAwake }
        guard tunnels.count < Self.maxTunnels, tunnels.filter({ !$0.carrier.isAwake }).count < Self.maxNotAwake,
              tunnels.filter({ $0.viewer == viewer }).count < Self.maxEach else { return no(.busy) }
        guard hooks.viewers().contains(viewer), hooks.link() == link else { return no(.notNow) }
        let nH = AwayPair.random()
        let c = AwayCarrier(line: line, call: call, viewer: false, keys: pair.tunnel(viewer: nV, host: nH))
        tunnels.append((viewer, link, c))
        line.take(call) { c.hear($0) }
        say(.yes, nH)
        hooks.session(c, viewer)
    }
}
