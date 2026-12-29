import CryptoKit
import GlideCore
import XCTest
@testable import GlideKit

/// One computer behind several addresses: 127.0.0.1 stands for its address in a VPN, 127.0.0.2 for the one in the
/// local network.
final class WaysTests: XCTestCase {
    private let me = Curve25519.KeyAgreement.PrivateKey()
    private static let pairs = ["--pair", "60", "--pair-confirm", "yes"]
    private static let home = [WakeNetwork(ip: IPv4("127.0.0.9")!, prefix: 28, name: "lan0"), WakeNetwork(ip: IPv4("10.9.0.2")!, prefix: 32, name: "vpn0", isTunnel: true)]
    /// The same kind of network with nobody the person knows.
    private static let elsewhere = [WakeNetwork(ip: IPv4("192.0.2.9")!, prefix: 24, name: "lan0")]

    /// A host that is paired and has a card with `card`'s address.
    private func paired(_ options: [String] = [], card: String = "127.0.0.2") throws -> (MockHost, ComputerStore) {
        let host = try MockHost(Self.pairs + ["--card", card] + options)
        let first = Client(host, identity: me)
        XCTAssertTrue(first.pair(), host.log)
        XCTAssertTrue(until(5) { (try? first.store.load().wakeCards(for: first.target).count) == 1 }, host.log)
        first.link.close()
        Thread.sleep(forTimeInterval: 0.5)
        host.clearLog()
        return (host, first.store)
    }

    private func streams(_ c: Client, _ host: MockHost, file: StaticString = #filePath, line: UInt = #line) {
        XCTAssertTrue(until(10) { c.state.phase == .streaming && c.frames > 2 }, host.log, file: file, line: line)
        XCTAssertFalse(c.phases.contains(.pairing), file: file, line: line)
    }

    func testAnotherAddressNeedsNoNewPairing() throws {
        let (host, store) = try paired(["--bind", "0.0.0.0"])
        store.update { $0.add(name: "Studio", address: "127.0.0.1:\(host.port)") }
        let c = Client(host, identity: me, store: store, at: "127.0.0.3")
        streams(c, host)
        XCTAssertTrue(until(2) { c.notices.contains("This is Studio, already paired.") }, "\(c.notices)")
        let saved = try store.load()
        XCTAssertEqual(saved.pinnedHosts.count, 2)
        XCTAssertEqual(saved.pairedKeys.count, 1)
        XCTAssertEqual(saved.wakeCards(for: c.target).count, 1)
        c.link.close()

        // Forgotten under one address, it is forgotten under both.
        store.update { $0.forget(c.target) }
        XCTAssertTrue(try store.load().pinnedHosts.isEmpty)
        let again = Client(host, identity: me, store: store)
        // Its window for pairing closed after the first one.
        XCTAssertTrue(until(10) { again.state.overlay.card.detail.contains("isn't accepting pairing") }, "\(again.state)")
    }

    func testTakesTheDirectWay() throws {
        let (host, store) = try paired(["--bind", "0.0.0.0"])
        var c = Client(host, identity: me, store: store, networks: { Self.home })
        streams(c, host)
        // On a busy machine the direct way can take longer than its head start: then once more.
        for _ in 0..<4 where host.log.contains("connected to 127.0.0.1") {
            c.link.close()
            Thread.sleep(forTimeInterval: 1)
            host.clearLog()
            c = Client(host, identity: me, store: store, networks: { Self.home })
            streams(c, host)
        }
        XCTAssertTrue(host.log.contains("connected to 127.0.0.2"), host.log)
        XCTAssertFalse(host.log.contains("connected to 127.0.0.1"), "the address in the VPN isn't even tried: \(host.log)")
        XCTAssertNil(try store.load().pinnedHosts[c.target.pinKey]?.foundAt, "that would be tried first everywhere")
    }

    func testKnocksNowhereElse() throws {
        let (host, store) = try paired(["--bind", "0.0.0.0"])
        let c = Client(host, identity: me, store: store, networks: { Self.elsewhere })
        streams(c, host)
        Thread.sleep(forTimeInterval: 2)
        XCTAssertFalse(host.log.contains("connected to 127.0.0.2"), host.log)
    }

    func testMovesInTheMiddleOfASession() throws {
        let (host, store) = try paired(["--bind", "0.0.0.0"])
        let place = Place(Self.elsewhere)
        let c = Client(host, identity: me, store: store, networks: { place.networks })
        streams(c, host)
        Thread.sleep(forTimeInterval: 2)
        place.networks = Self.home
        c.link.networkChanged(online: true)
        XCTAssertTrue(until(10) { host.log.contains("connected to 127.0.0.2") && c.phases.filter { $0 == .streaming }.count == 2 }, host.log)
        let before = c.frames
        XCTAssertTrue(until(5) { c.frames > before + 5 })
        XCTAssertEqual(c.phases.suffix(3), [.handshaking, .authenticating, .streaming], "no new attempt in between")
        XCTAssertFalse(c.state.overlay.card.isVisible)
    }

    /// In another network, the same address is somebody else's computer.
    func testAStrangerLearnsNothing() throws {
        let (host, store) = try paired()
        let stranger = try MockHost(Self.pairs + ["--bind", "127.0.0.2"], port: host.port)
        let c = Client(host, identity: me, store: store, networks: { Self.home })
        streams(c, host)
        XCTAssertTrue(stranger.log.contains("connected to 127.0.0.2"), "it was tried: \(stranger.log)")
        Thread.sleep(forTimeInterval: 2.5)
        XCTAssertFalse(stranger.log.contains("Test phone"), stranger.log)
        XCTAssertFalse(stranger.log.contains(GlideHandshake.fingerprint(me.publicKey.rawRepresentation)), stranger.log)
        XCTAssertEqual(stranger.log.components(separatedBy: "connected to").count, 2, "once: \(stranger.log)")
        XCTAssertEqual(try store.load().pairedKeys.count, 1)
        XCTAssertEqual(c.phases.filter { $0 == .streaming }.count, 1)
    }

    func testAnAddressThatDoesntAnswerCostsLittle() throws {
        let (host, store) = try paired(card: "127.0.0.5")
        let start = Date()
        let c = Client(host, identity: me, store: store, networks: { Self.home })
        streams(c, host)
        XCTAssertLessThan(Date().timeIntervalSince(start), 2)
    }

    /// Two entries were combined: the address that is left doesn't answer here, the other one does.
    func testGoesOnWithTheOtherAddress() throws {
        let (host, store) = try paired()
        let gone = ViewerTarget(host: "127.0.0.7", port: host.port)
        store.update { c in c.recognize(gone, key: c.pinnedKey(for: ViewerTarget(host: "127.0.0.1", port: host.port))!) }
        let c = Client(host, identity: me, store: store, at: "127.0.0.7")
        streams(c, host)
        XCTAssertFalse(c.phases.contains(.idle), "\(c.phases)")
    }

    /// A computer paired via Bonjour (`.local`) falls back cleanly when mDNS can't resolve (e.g. over an L3 VPN).
    func testLocalMdnsFallbackAndRememberPlace() throws {
        let (host, store) = try paired()
        let key = try XCTUnwrap(store.load().pinnedKey(for: ViewerTarget(host: "127.0.0.1", port: host.port)))
        let local = ViewerTarget(host: "no-such-glide-host.local", port: host.port)
        store.update { c in
            c.recognize(local, key: key)
            c.rememberPlace(local, key: key, hostName: "Studio", dns: "studio.example.lan", peer: "10.0.1.4")
        }
        let saved = try store.load()
        let pin = try XCTUnwrap(saved.pinnedHosts[local.pinKey])
        XCTAssertEqual(pin.foundAt, "10.0.1.4:\(host.port)")
        XCTAssertEqual(pin.networkNames, ["studio.example.lan", "studio.local"])
        let cands = FindAgain.candidates([], target: local, pin: pin, wakeCards: [PowerCard(mac: [2, 0, 0, 0, 0, 1], ip: IPv4("10.0.1.5")!)], skipBefore: true)
        XCTAssertEqual(cands.saved, 0)
        XCTAssertEqual(cands.all.map(\.display), [
            "no-such-glide-host.local:\(host.port)",
            "studio.example.lan:\(host.port)",
            "10.0.1.4:\(host.port)",
            "10.0.1.5:\(host.port)",
            "no-such-glide-host:\(host.port)",
            "studio.local:\(host.port)",
        ])
        // End-to-end over a VPN tunnel (no same-subnet direct way): fallback races immediately without the 1.5 s wait.
        let vpnOnly = [WakeNetwork(ip: IPv4("10.9.0.2")!, prefix: 32, name: "utun0", isTunnel: true)]
        XCTAssertEqual(DirectWay.othersDelay(for: local, networks: vpnOnly, hasDirect: false), 0)
        let start = Date()
        let c = Client(host, identity: me, store: store, at: "no-such-glide-host.local", networks: { vpnOnly })
        streams(c, host)
        XCTAssertLessThan(Date().timeIntervalSince(start), 2.5)
        XCTAssertFalse(c.phases.contains(.idle), "\(c.phases)")
    }

    private final class Place: @unchecked Sendable {
        private let lock = NSLock()
        private var now: [WakeNetwork]
        init(_ n: [WakeNetwork]) { now = n }
        var networks: [WakeNetwork] {
            get { lock.withLock { now } }
            set { lock.withLock { now = newValue } }
        }
    }
}

final class PinsTests: XCTestCase {
    private let a = ViewerTarget(host: "10.9.0.1", port: 7420), b = ViewerTarget(host: "192.168.1.20", port: 7420)
    private let key = Data(repeating: 1, count: 32), other = Data(repeating: 2, count: 32)

    func testWhoIsTrusted() {
        XCTAssertEqual(Pins.judge(key, pinned: key, known: [key], pairAsked: false), .paired)
        XCTAssertEqual(Pins.judge(key, pinned: nil, known: [key], pairAsked: false), .known)
        XCTAssertEqual(Pins.judge(key, pinned: nil, known: [other], pairAsked: false), .pair)
        XCTAssertEqual(Pins.judge(key, pinned: nil, known: [key], pairAsked: true), .pair)
        XCTAssertEqual(Pins.judge(key, pinned: key, known: [key], pairAsked: true), .pair)
        // A known key at the address of another computer is still a wrong one.
        for asked in [false, true] { XCTAssertEqual(Pins.judge(key, pinned: other, known: [key, other], pairAsked: asked), .refused) }
    }

    private func config() -> ViewerConfig {
        var c = ViewerConfig()
        c.connections = [SavedConnection(id: "a", name: "Studio", address: a.display), SavedConnection(id: "b", name: "Studio at home", address: b.display, favorite: true)]
        c.pin(a, key: key, name: "Studio Mac", at: Date(timeIntervalSince1970: 0))
        c.setWakeCards([PowerCard(mac: [2, 0, 0, 0, 0, 1], ip: IPv4("192.168.1.20")!)], for: a)
        return c
    }

    private func remove(_ id: String, _ c: inout ViewerConfig) -> Bool {
        let t = c.connections.first { $0.id == id }!.target!
        c.remove(id: id)
        return c.forgetUnused(t)
    }

    func testOneComputerWithTwoAddresses() throws {
        var c = config()
        XCTAssertNil(c.recognize(b, key: other), "an unknown key changes nothing")
        XCTAssertNil(c.pinnedKey(for: b))
        XCTAssertEqual(c.recognize(b, key: key), "Studio")
        XCTAssertEqual(c.otherAddresses(of: a), [b])
        XCTAssertEqual(c.wakeCards(for: b).count, 1)
        // The file is one that older versions read.
        let back = try JSONDecoder().decode(ViewerConfig.self, from: JSONEncoder().encode(c))
        XCTAssertEqual(back.pinnedKey(for: b), key)

        // Out of the list, still known: the other entry is the same computer.
        var one = c
        XCTAssertEqual(one.twin(of: one.connections[1])?.id, "a")
        XCTAssertTrue(one.combine(id: "b"))
        XCTAssertEqual(one.connections.map(\.id), ["a"])
        XCTAssertTrue(one.connections[0].favorite)
        XCTAssertEqual(one.otherAddresses(of: a), [b])
        XCTAssertFalse(one.combine(id: "a"), "the last one stays")

        // Deleted, not combined: only this address goes, until the last entry does.
        one = c
        XCTAssertFalse(remove("b", &one))
        XCTAssertNil(one.pinnedKey(for: b))
        XCTAssertEqual(one.pinnedKey(for: a), key)
        XCTAssertFalse(remove("b", &c))
        c.recognize(b, key: key)
        XCTAssertTrue(remove("a", &c))
        XCTAssertTrue(c.pinnedHosts.isEmpty && c.wake.isEmpty)
    }

    /// What a computer with `k` gets at `t`.
    private func verdict(_ k: Data, at t: ViewerTarget, _ c: ViewerConfig) -> Pins.Verdict {
        Pins.judge(k, pinned: c.pinnedKey(for: t), known: c.knownKeys(for: t), pairAsked: false)
    }

    /// The entry of a paired computer gets the address `b`, and the list has no other one for it.
    private func moved() throws -> ViewerConfig {
        var c = config()
        c.connections.removeLast()
        c.change(0) { $0.address = b.display }
        // What the file keeps.
        return try JSONDecoder().decode(ViewerConfig.self, from: JSONEncoder().encode(c))
    }

    func testAnEntryLeadsToAnotherComputer() throws {
        var c = try moved()
        let anywhere = ViewerTarget(host: "192.168.1.77", port: 7421)
        XCTAssertEqual(verdict(other, at: b, c), .pair)
        XCTAssertEqual(verdict(key, at: anywhere, c), .pair, "only where the entry leads now")
        c.pin(b, key: other, name: "", at: Date())
        XCTAssertEqual(c.pairedKeys, [other], "nobody could unpair the first one any more")
        XCTAssertEqual(verdict(key, at: anywhere, c), .pair)
        XCTAssertEqual(verdict(key, at: a, c), .pair)
        XCTAssertEqual(verdict(other, at: anywhere, c), .known)
        XCTAssertTrue(c.wake.isEmpty)
        XCTAssertNil(c.connections[0].movedFrom)

        // Another entry is the first computer: it stays.
        c = config()
        c.recognize(b, key: key)
        let new = ViewerTarget(host: "192.168.1.88", port: 7421)
        c.change(1) { $0.address = new.display }
        c.pin(new, key: other, name: "", at: Date())
        XCTAssertEqual(verdict(key, at: anywhere, c), .known)
        XCTAssertNil(c.pinnedKey(for: b), "that address was the changed entry's")
    }

    func testAnEntryLeadsToTheSameComputerAtItsNewAddress() throws {
        var c = try moved()
        XCTAssertEqual(verdict(key, at: b, c), .known)
        XCTAssertEqual(c.recognize(b, key: key), "Studio")
        XCTAssertNil(c.connections[0].movedFrom)
        XCTAssertEqual(c.otherAddresses(of: b), [a])

        // Twice, and back, before anything answered.
        c = try moved()
        c.change(0) { $0.address = "192.168.1.88" }
        XCTAssertEqual(verdict(key, at: c.connections[0].target!, c), .known)
        c.change(0) { $0.address = a.display }
        XCTAssertNil(c.connections[0].movedFrom)
        XCTAssertEqual(verdict(key, at: a, c), .paired)

        // Removed meanwhile.
        c = try moved()
        let gone = c.connections.removeLast()
        XCTAssertTrue(c.forgetUnused(gone))
        XCTAssertTrue(c.pinnedHosts.isEmpty)
    }

    /// Older versions left the key behind when an entry's address was changed.
    func testAKeyWithoutAnEntryCountsAtItsAddressOnly() {
        var c = config()
        c.connections = []
        XCTAssertEqual(verdict(key, at: a, c), .paired)
        XCTAssertEqual(verdict(key, at: b, c), .pair)
    }

    func testTheOldKeyDoesntComeBack() {
        var c = config()
        c.recognize(b, key: key)
        // The computer at `a` has another key now, and the person pairs with it.
        c.forget(a)
        c.pin(a, key: other, name: "", at: Date())
        XCTAssertEqual(c.pairedKeys, [other])
        XCTAssertNil(c.pinnedKey(for: b))
    }

    /// An address without a port is dialed on the port that answered there, and so is the direct way.
    func testAddressesWithoutAPort() {
        let open = ViewerTarget.parse("studio.example")!, away = ViewerTarget.parse("10.9.0.1")!
        var c = ViewerConfig()
        c.pin(open, key: key, name: "", at: Date(timeIntervalSince1970: 0), port: 7422)
        c.recognize(away, key: key, port: 7421)
        c.setWakeCards([PowerCard(mac: [2, 0, 0, 0, 0, 1], ip: IPv4("192.168.1.20")!)], for: open)
        XCTAssertEqual(c.otherAddresses(of: away).map(\.display), ["studio.example:7422"])
        XCTAssertEqual(c.otherAddresses(of: open).map(\.display), ["10.9.0.1:7421"])
        XCTAssertEqual(c.wake.count, 2)
        let lan = WakeNetwork(ip: IPv4("192.168.1.7")!, prefix: 24, name: "en0")
        XCTAssertEqual(DirectWay.ways(to: open, in: c, networks: [lan]).map(\.target.display), ["192.168.1.20:7422"])
        XCTAssertEqual(c.forget(open), true)
        XCTAssertTrue(c.pinnedHosts.isEmpty && c.wake.isEmpty)
    }

    func testDirectWays() {
        let c = config()
        func ways(_ n: [WakeNetwork], first: ViewerTarget? = nil) -> [DirectWay.Way] { DirectWay.ways(to: a, first: first, in: c, networks: n) }
        let lan = WakeNetwork(ip: IPv4("192.168.1.7")!, prefix: 24, name: "en0"), vpn = WakeNetwork(ip: IPv4("10.9.0.2")!, prefix: 24, name: "utun3", isTunnel: true)
        XCTAssertEqual(ways([lan, vpn]), [.init(b, interface: "en0")])
        XCTAssertEqual(ways([vpn]), [], "a VPN is no direct way")
        XCTAssertEqual(ways([WakeNetwork(ip: IPv4("192.168.2.7")!, prefix: 24, name: "en0"), vpn]), [])
        XCTAssertEqual(ways([WakeNetwork(ip: IPv4("192.168.1.20")!, prefix: 24, name: "en0"), vpn]), [], "that is this device")
        XCTAssertEqual(ways([lan], first: b), [], "it is dialed anyway")
        XCTAssertEqual(ways([lan, vpn], first: b), [.init(b, interface: "en0")], "the VPN may take it")
        var unpaired = c
        unpaired.pinnedHosts = [:]
        XCTAssertEqual(DirectWay.ways(to: a, in: unpaired, networks: [lan, vpn]), [])
    }
}
