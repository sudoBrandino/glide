import CryptoKit
import Foundation
import Network

/// The direct way to a paired computer in the same local network, whatever address was saved and also with a VPN
/// on (docs/WINDOWS_HOST.md, "The direct way comes first"). Mirrors the Rust viewer's `direct_way`.
///
/// The computer said itself which addresses its network cards have (PROTOCOL.md §12.1). One of them is tried only
/// if it lies in a network that this device is in right now. The same address can belong to somebody else's
/// computer in another network: that one sees a connection that ends before this device says who it is.
public enum DirectWay {
    /// What the direct way gets before the usual one is tried as well. In a local network it takes a few milliseconds.
    public static let headStart: TimeInterval = 0.3
    /// The computer's other addresses follow when the usual way has taken this long.
    public static let othersAfter: TimeInterval = 1.5

    /// Delay before racing fallback addresses alongside the saved address. When dialing a `.local` mDNS
    /// name while a VPN tunnel is active and no same-subnet direct way exists, mDNS will not cross the
    /// L3 VPN — start pinned-key fallbacks immediately instead of waiting `othersAfter`.
    public static func othersDelay(for target: ViewerTarget, networks: [WakeNetwork], hasDirect: Bool) -> TimeInterval {
        if !hasDirect && FindAgain.isLocalName(target.host) && networks.contains(where: \.isTunnel) { return 0 }
        return othersAfter
    }

    public struct Way: Equatable, Sendable {
        public var target: ViewerTarget
        /// The interface to use for it, around any VPN. nil: as the system routes.
        public var interface: String?
        public init(_ target: ViewerTarget, interface: String? = nil) { self.target = target; self.interface = interface }
    }

    /// The direct ways to the computer pinned for `t`. `first`: what is dialed otherwise. Empty: that is the direct
    /// way already, or none is known.
    public static func ways(to t: ViewerTarget, first: ViewerTarget? = nil, in cfg: ViewerConfig, networks: [WakeNetwork]) -> [Way] {
        guard let pin = cfg.pinnedHosts[t.pinKey], pin.keyData != nil else { return [] }
        // It is paired, so its port is known.
        let to = t.dialed(pin.port), first = first?.dialed(pin.port) ?? to
        func near(_ to: ViewerTarget) -> Way? {
            guard let ip = IPv4(FindAgain.unmapped(to.host)),
                  let n = networks.first(where: { !$0.isTunnel && $0.isShared && $0.contains(ip) }), !networks.contains(where: { $0.ip == ip }) else { return nil }
            return Way(to, interface: n.name)
        }
        // Without a VPN, the system takes the direct way to an address in the local network by itself.
        if near(first) != nil, !networks.contains(where: \.isTunnel) { return [] }
        let cards = cfg.wakeCards(for: t).filter(\.isUsable).map { ViewerTarget(host: $0.ip.description, port: to.port) }
        let found = pin.foundAt.flatMap { ViewerTarget.parse($0) }.map { [$0] } ?? []
        var out: [Way] = []
        for w in (cards + [to] + found + cfg.otherAddresses(of: t)).compactMap(near) where !out.contains(where: { $0.target.pinKey == w.target.pinKey }) { out.append(w) }
        return Array(out.prefix(4))
    }
}

/// Several ways to one paired computer at once. The first that proves the pinned key wins, and the others are
/// closed before they have said who this device is. No key but the pinned one ever counts, and nothing is paired.
/// Everything runs on `queue`.
public final class WayRace {
    public struct Lane {
        public var way: DirectWay.Way
        public var after: TimeInterval
        public init(_ way: DirectWay.Way, after: TimeInterval = 0) { self.way = way; self.after = after }
    }

    /// The one that proved the key: `finish` goes on with the handshake.
    public struct Winner {
        public let channel: SecureChannel
        public let way: DirectWay.Way
        public let finish: (@escaping (Result<SecureChannel.ViewerConnected, Error>) -> Void) -> Void
    }

    private final class Run {
        let lane: Lane
        var channel: SecureChannel?
        var timer: DispatchWorkItem?
        var over = false
        var done: ((Result<SecureChannel.ViewerConnected, Error>) -> Void)?
        init(_ lane: Lane) { self.lane = lane }
    }

    private static let limit: TimeInterval = 4

    private let queue: DispatchQueue, identity: Curve25519.KeyAgreement.PrivateKey, name: String, pin: Data
    private let log: (String) -> Void
    private let proofs: SessionProofs
    private var runs: [Run]
    private var won: ((Winner) -> Void)?
    /// Tried, and it wasn't the way.
    public var onFailed: (DirectWay.Way) -> Void = { _ in }
    /// Every one has failed. Not called after a win or `cancel`.
    private var lost: (() -> Void)?

    public init(_ lanes: [Lane], queue: DispatchQueue, identity: Curve25519.KeyAgreement.PrivateKey, name: String, pin: Data, proofs: SessionProofs, log: @escaping (String) -> Void) {
        self.proofs = proofs
        self.queue = queue; self.identity = identity; self.name = name; self.pin = pin; self.log = log
        // The first ones a moment earlier: a cable before Wi-Fi.
        runs = lanes.enumerated().map { Run(Lane($1.way, after: $1.after + Double($0) * 0.02)) }
    }

    public func start(won: @escaping (Winner) -> Void, lost: @escaping () -> Void) {
        (self.won, self.lost) = (won, lost)
        for r in runs { wait(r, r.lane.after) }
    }

    /// The usual way failed: what hasn't begun yet begins now.
    public func hurry() { for r in runs where !r.over && r.channel == nil { wait(r, 0) } }

    public func cancel() {
        (won, lost) = (nil, nil)
        for r in runs { end(r) }
    }

    private func wait(_ r: Run, _ s: TimeInterval) {
        r.timer?.cancel()
        let w = DispatchWorkItem { [weak self] in self?.dial(r) }
        r.timer = w
        queue.asyncAfter(deadline: .now() + s, execute: w)
    }

    private func dial(_ r: Run) {
        guard !r.over, r.channel == nil, let port = NWEndpoint.Port(rawValue: r.lane.way.target.port) else { return failed(r, "no port") }
        let p = SecureChannel.tcpParameters()
        // A VPN is an "other" interface.
        if r.lane.way.interface != nil { p.prohibitedInterfaceTypes = [.other, .cellular] }
        let conn = NWConnection(host: NWEndpoint.Host(r.lane.way.target.host), port: port, using: p)
        let ch = SecureChannel(connection: conn, queue: queue)
        ch.maxRecordBytes = SecureChannel.preAuthMaxRecord
        r.channel = ch
        conn.stateUpdateHandler = { [weak self, weak r] st in
            guard let self, let r, !r.over, r.done == nil else { return }
            switch st {
            case .ready: self.shake(r, ch)
            case let .failed(e), let .waiting(e): self.failed(r, "\(e)")
            default: break
            }
        }
        r.timer?.cancel()
        let w = DispatchWorkItem { [weak self, weak r] in if let r { self?.failed(r, "no answer") } }
        r.timer = w
        queue.asyncAfter(deadline: .now() + Self.limit, execute: w)
        conn.start(queue: queue)
    }

    private func shake(_ r: Run, _ ch: SecureChannel) {
        ch.performHandshake(identity: identity, proofs: proofs, name: name, pinned: pin, proved: { [weak self, weak r] go in
            if let self, let r { self.win(r, ch, go) }
        }, completion: { [weak self] res in  // keeps `r` until the handshake is over
            guard !r.over else { return }
            if let done = r.done { r.done = nil; done(res) } else if case let .failure(e) = res { self?.failed(r, "\(e)") }
        })
    }

    private func win(_ r: Run, _ ch: SecureChannel, _ go: @escaping () -> Void) {
        guard !r.over, let won else { return }
        r.timer?.cancel()
        for other in runs where other !== r { end(other) }
        (self.won, lost) = (nil, nil)
        won(Winner(channel: ch, way: r.lane.way) { done in
            r.done = done
            go()
        })
    }

    private func failed(_ r: Run, _ why: String) {
        guard !r.over else { return }
        log("\(r.lane.way.target.display) isn't the way (\(why))")
        end(r)
        onFailed(r.lane.way)
        guard runs.allSatisfy(\.over), let lost else { return }
        (won, self.lost) = (nil, nil)
        lost()
    }

    private func end(_ r: Run) {
        r.over = true
        r.timer?.cancel()
        r.channel?.close()
        r.channel = nil
    }
}
