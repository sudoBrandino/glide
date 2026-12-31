import CryptoKit
@testable import GlideCore
@testable import GlideKit
import Network
import XCTest

/// From anywhere (docs/design/AWAY.md): the real call and tunnel, over a meeting point in this process, to the mock host.
/// Nothing leaves this computer.
final class AwayTests: XCTestCase {
    private static let key = String(repeating: "A", count: 26)
    private static let link = "https://meet.example.org/#" + key, other = "https://other.example.org/#" + key
    /// Nobody listens there.
    private static let nowhere = ViewerTarget(host: "127.0.0.1", port: 9)
    private let me = Curve25519.KeyAgreement.PrivateKey()
    private var hosts: [MockHost] = []
    private let usual = AwayCall.answerWithin

    override func setUp() { AwayUdp.onlyLoopback = true }
    override func tearDown() {
        hosts = []
        AwayUdp.onlyLoopback = false
        AwayCall.answerWithin = usual
    }

    /// A host that is paired with `me`, and what is saved about it.
    private func paired(_ options: [String] = []) throws -> (MockHost, ComputerStore, ViewerTarget) {
        let host = try MockHost(["--pair", "60", "--pair-confirm", "yes"] + options)
        hosts.append(host)
        let c = Client(host, identity: me)
        XCTAssertTrue(c.pair(), host.log)
        // What it says about itself follows the first picture.
        XCTAssertTrue(until(5) { !options.contains("--card") || (try? c.store.load().wakeCards(for: c.target).count) == 1 }, host.log)
        XCTAssertTrue(until(5) { !options.contains("--away") || self.pin(c.store, c.target)?.away != nil }, host.log)
        c.link.close()
        XCTAssertTrue(until(5) { c.log.contains { $0.hasPrefix("over:") } })
        Thread.sleep(forTimeInterval: 0.3)
        host.clearLog()
        return (host, c.store, c.target)
    }

    /// The same computer, saved under an address where nobody answers. `learned`: the server that it named.
    private func saved(_ host: MockHost, at target: ViewerTarget = nowhere, learned: String? = link) throws -> ComputerStore {
        let store = ComputerStore(directory: host.folder.appendingPathComponent("away-\(UUID().uuidString)")), key = try host.identity().publicKey.rawRepresentation
        XCTAssertNil(store.update {
            $0.pin(target, key: key, name: "Test host", at: Date())
            $0.setAway(target, key: key, learned)
        })
        return store
    }

    private func pin(_ c: ComputerStore, _ t: ViewerTarget) -> PinnedHostEntry? { (try? c.load())?.pinnedHosts[t.pinKey] }

    private func streams(_ c: Client, _ host: MockHost, file: StaticString = #filePath, line: UInt = #line) {
        XCTAssertTrue(until(15) { c.state.phase == .streaming && c.frames > 5 }, "\(c.log) \(host.log)", file: file, line: line)
    }

    // MARK: What a computer says about its server (PROTOCOL.md §3.9)

    func testKeepsWhereTheComputerCanBeReached() throws {
        let (host, store, target) = try paired(["--away", Self.link])
        XCTAssertEqual(pin(store, target)?.away, Self.link, "said in the first session already")
        for (says, kept) in [("off", nil), (Self.other, Self.other), ("none", nil), ("http://127.0.0.1/#" + Self.key, nil)] as [(String, String?)] {
            host.stop()
            try host.run(["--away", says])
            store.update { $0.setAway(target, key: self.pin(store, target)!.keyData!, Self.link) }
            let c = Client(host, identity: me, store: store)
            streams(c, host)
            XCTAssertTrue(until(5) { pin(store, target)?.away == kept }, says)
            XCTAssertFalse(host.log.contains("AwayServer"), "nothing to offer: \(host.log)")
            XCTAssertFalse(c.log.contains { $0.contains(Self.key) }, "the server's key is never logged")
            c.link.close()
        }
    }

    func testOffersItsOwnServerOnlyToAComputerWithoutOne() throws {
        let (host, store, target) = try paired()
        XCTAssertNil(store.useServer(Self.other))
        for (says, kept, offers) in [("none", Self.other, true), (Self.link, Self.link, false), ("off", nil, false)] as [(String, String?, Bool)] {
            host.stop()
            try host.run(["--away", says])
            let c = Client(host, identity: me, store: store)
            streams(c, host)
            XCTAssertTrue(until(5) { pin(store, target)?.away == kept }, says)
            XCTAssertEqual(until(offers ? 5 : 1) { host.log.contains("AwayServer 1 https://other.example.org") }, offers, host.log)
            c.link.close()
        }
        // Turned off here, nothing is offered either.
        XCTAssertNil(store.turnAway(on: false))
        host.stop()
        try host.run(["--away", "none"])
        let c = Client(host, identity: me, store: store)
        streams(c, host)
        XCTAssertFalse(until(1) { host.log.contains("AwayServer") }, host.log)
    }

    // MARK: Calling

    func testAnswersFromAnywhere() throws {
        let (host, _, _) = try paired(), meeting = Meeting()
        let desk = try Desk(meeting, Self.link, host, viewer: me), store = try saved(host)
        let c = Client(host, identity: me, store: store, target: Self.nowhere, sockets: meeting.factory)
        streams(c, host)
        XCTAssertEqual(meeting.rings, 1)
        XCTAssertEqual(meeting.addresses, ["wss://meet.example.org:443/v1/meet"])
        XCTAssertGreaterThan(meeting.carried, 10_000, "the pictures came through the server")
        XCTAssertFalse(c.phases.contains(.idle), "one attempt: \(c.phases)")
        XCTAssertFalse(c.phases.contains(.pairing))
        XCTAssertTrue(c.log.contains("connected from anywhere"), "\(c.log)")
        XCTAssertTrue(c.log.contains("viewer handshake v3"), "the inner session negotiated v3 through the meeting point")
        XCTAssertNil(pin(store, Self.nowhere)?.foundAt, "the tunnel's end says nothing about where the computer is")
        // Both ways.
        c.link.send(.key(0x04, down: true))
        c.link.send(.key(0x04, down: false))
        XCTAssertTrue(until(5) { host.log.contains("Key usage=0x04 up") }, host.log)
        XCTAssertTrue(until(5) { c.stats?.away == .relayed }, "\(String(describing: c.stats))")
        XCTAssertTrue(try XCTUnwrap(c.stats).lines.contains("from anywhere, through the server"))
        XCTAssertFalse(try XCTUnwrap(c.stats).udp)

        // What it announces is the same as at home.
        let said = try XCTUnwrap(host.log.components(separatedBy: "caps=0b").dropFirst().first?.prefix { "01".contains($0) })
        let caps = CodecCaps(rawValue: try XCTUnwrap(UInt32(said, radix: 2)))
        XCTAssertTrue(caps.isDisjoint(with: [.secureScreens]), "\(said)")

        // Leaving ends the call, on both sides.
        c.link.close()
        XCTAssertTrue(until(5) { desk.over == 1 && meeting.open == 1 }, "only the host still waits: \(meeting.open)")
    }

    /// Only where a computer has a network of its own: two ports on its address find each other.
    func testMovesToTheDirectWay() throws {
        #if os(Linux)
        guard AwayAddress.own(v6: false)?.maySend == true else { throw XCTSkip("no network here") }
        AwayUdp.onlyLoopback = false
        let (host, _, _) = try paired(), meeting = Meeting()
        let desk = try Desk(meeting, Self.link, host, viewer: me)
        let c = Client(host, identity: me, store: try saved(host), target: Self.nowhere, sockets: meeting.factory)
        streams(c, host)
        XCTAssertTrue(until(10) { c.stats?.away == .direct }, "\(c.log)")
        XCTAssertTrue(try XCTUnwrap(c.stats).lines.contains("from anywhere, directly"))
        let before = c.frames, carried = meeting.carried
        XCTAssertTrue(until(5) { c.frames > before + 30 })
        XCTAssertLessThan(meeting.carried - carried, 100_000, "the server has next to nothing to do any more")
        withExtendedLifetime(desk) {}
        #else
        throw XCTSkip("on a Mac, the firewall could ask; mac/Tests has this one")
        #endif
    }

    func testAtHomeTheServerHearsNothing() throws {
        let (host, _, target) = try paired(), meeting = Meeting()
        let c = Client(host, identity: me, store: try saved(host, at: target), sockets: meeting.factory)
        streams(c, host)
        Thread.sleep(forTimeInterval: 1.5)
        XCTAssertEqual(meeting.addresses, [])
        XCTAssertNil(c.stats?.away)
    }

    /// The address is slow, and faster than the server.
    func testTheAddressEndsTheCall() throws {
        let (host, _, target) = try paired(), meeting = Meeting()
        meeting.answer = .never
        host.freeze(true)
        let c = Client(host, identity: me, store: try saved(host, at: target), sockets: meeting.factory)
        XCTAssertTrue(until(5) { meeting.rings == 1 }, "\(c.log)")
        XCTAssertEqual(meeting.open, 1)
        host.freeze(false)
        streams(c, host)
        XCTAssertTrue(until(3) { meeting.open == 0 }, "nobody waits for an answer any more")
        XCTAssertFalse(c.log.contains("connected from anywhere"))
        XCTAssertEqual(c.phases.filter { $0 == .streaming }.count, 1)
    }

    /// Another computer has the address now: the one that is meant is still found.
    func testAStrangerAtTheAddress() throws {
        let (host, _, _) = try paired(), stranger = try MockHost(), meeting = Meeting()
        hosts.append(stranger)
        let at = ViewerTarget(host: "127.0.0.1", port: stranger.port), store = try saved(host, at: at)
        let desk = try Desk(meeting, Self.link, host, viewer: me)
        let c = Client(host, identity: me, store: store, target: at, sockets: meeting.factory)
        streams(c, host)
        XCTAssertFalse(c.state.keyChanged)
        c.link.close()
        XCTAssertTrue(until(5) { desk.over == 1 })

        // Not at the server either: then the other key is what matters.
        meeting.answer = .nobody
        let again = Client(host, identity: me, store: store, target: at, sockets: meeting.factory)
        XCTAssertTrue(until(10) { again.state.phase == .stopped }, "\(again.state)")
        XCTAssertTrue(again.state.keyChanged)
        guard case .otherKey = again.state.trouble else { return XCTFail("\(String(describing: again.state.trouble))") }
    }

    func testNeverPairsThroughTheServer() throws {
        let host = try MockHost(["--pair", "60"]), meeting = Meeting(), store = ComputerStore(directory: host.folder.appendingPathComponent("new"))
        hosts.append(host)
        XCTAssertNil(store.useServer(Self.link))
        let c = Client(host, identity: me, store: store, target: Self.nowhere, sockets: meeting.factory)
        XCTAssertTrue(until(5) { c.state.trouble == .refused }, "\(c.state)")
        Thread.sleep(forTimeInterval: 1)
        XCTAssertEqual(meeting.addresses, [])
    }

    /// The person comes home in the middle of a session: it goes on without the server.
    func testComesHome() throws {
        // Nobody listens at the address, and the computer's network card has another one.
        let (host, _, _) = try paired(["--card", "127.0.0.1"]), meeting = Meeting(), desk = try Desk(meeting, Self.link, host, viewer: me)
        let old = ViewerTarget(host: "127.0.0.2", port: host.port), store = try saved(host, at: old)
        let place = Networks()
        let c = Client(host, identity: me, store: store, target: old, networks: { place.now }, sockets: meeting.factory)
        streams(c, host)
        XCTAssertTrue(c.log.contains("connected from anywhere"), "\(c.log)")
        Thread.sleep(forTimeInterval: 2)
        place.now = [WakeNetwork(ip: IPv4("127.0.0.9")!, prefix: 28, name: "lan0")]
        c.link.networkChanged(online: true)
        XCTAssertTrue(until(10) { c.phases.filter { $0 == .streaming }.count == 2 }, "\(c.log)")
        XCTAssertTrue(until(5) { c.stats?.away == nil && desk.over == 1 && meeting.open == 1 })
        XCTAssertEqual(c.phases.suffix(3), [.handshaking, .authenticating, .streaming], "no new attempt in between")
        XCTAssertEqual(meeting.rings, 1)
    }

    // MARK: When that doesn't work either

    func testSaysWhatHelpsMost() throws {
        AwayCall.answerWithin = 0.5
        let (host, _, _) = try paired(), words = DeviceWords(device: "iPhone")
        for (answer, why, said) in [(.nobody, .notThere, "off, asleep or offline"), (.busy, .busy, "is busy"), (.notNow, .notNow, "isn't taking connections right now"),
                                    (.never, .noAnswer, "didn't answer"), (.refuses, .line(.key), "doesn't accept this link any more")] as [(Meeting.Answer, AwayNoCall, String)] {
            let meeting = Meeting(), desk = try Desk(meeting, Self.link, host, viewer: me)
            meeting.answer = answer
            let c = Client(host, identity: me, store: try saved(host), target: Self.nowhere, sockets: meeting.factory)
            XCTAssertTrue(until(10) { c.state.trouble != nil }, "\(answer): \(c.log)")
            XCTAssertEqual(c.state.trouble, .away(why))
            let page = try XCTUnwrap(words.page(c.state))
            XCTAssertEqual(page.title, "Desk doesn’t answer")
            XCTAssertTrue(page.detail.contains(said) && page.detail.hasSuffix(". Glide keeps trying."), page.detail)
            XCTAssertEqual(page.action, .tryNow)
            XCTAssertEqual(c.frames, 0)
            c.link.close()
            XCTAssertTrue(until(3) { meeting.open <= 1 }, "only the host still waits")
            withExtendedLifetime(desk) {}
        }
    }

    /// A server that only this device knows, and the computer isn't there: it may never have heard of that server.
    func testItsOwnServerSaysLess() throws {
        let (host, _, _) = try paired(), meeting = Meeting(), store = try saved(host, learned: nil)
        XCTAssertNil(store.useServer(Self.link))
        meeting.answer = .nobody
        let c = Client(host, identity: me, store: store, target: Self.nowhere, sockets: meeting.factory)
        XCTAssertTrue(until(10) { c.state.trouble != nil }, "\(c.log)")
        XCTAssertEqual(c.state.trouble, .refused)
        XCTAssertEqual(meeting.rings, 1)
    }

    /// Someone who isn't there isn't called every second, but at once when the person asks.
    func testRestsBetweenCalls() throws {
        let (host, _, _) = try paired(), meeting = Meeting()
        meeting.answer = .nobody
        let c = Client(host, identity: me, store: try saved(host), target: Self.nowhere, sockets: meeting.factory)
        XCTAssertTrue(until(10) { c.phases.filter { $0 == .idle }.count == 2 }, "\(c.phases)")
        XCTAssertEqual(meeting.rings, 1, "the second attempt is only at the address")
        XCTAssertEqual(c.state.trouble, .away(.notThere), "and it still says why")
        meeting.answer = .yes
        let desk = try Desk(meeting, Self.link, host, viewer: me)
        c.link.reconnect()
        streams(c, host)
        XCTAssertEqual(meeting.rings, 2)
        withExtendedLifetime(desk) {}
    }

    // MARK: Turning it off

    func testTurningItOffEndsTheSession() throws {
        let (host, _, _) = try paired(), meeting = Meeting(), desk = try Desk(meeting, Self.link, host, viewer: me), store = try saved(host)
        let c = Client(host, identity: me, store: store, target: Self.nowhere, sockets: meeting.factory)
        streams(c, host)
        XCTAssertNil(store.turnAway(on: false))
        XCTAssertTrue(until(5) { c.state.phase != .streaming && desk.over == 1 }, "\(c.log)")
        XCTAssertTrue(until(5) { c.state.trouble == .refused }, "\(c.state)")
        Thread.sleep(forTimeInterval: 1.5)
        XCTAssertEqual(meeting.rings, 1, "and nobody is called any more")
        XCTAssertNil(store.turnAway(on: true))
        c.link.reconnect()
        XCTAssertTrue(until(15) { c.phases.filter { $0 == .streaming }.count == 2 }, "\(c.log)")
    }

    func testAnotherServerEndsTheSession() throws {
        let (host, _, _) = try paired(), meeting = Meeting(), store = try saved(host, learned: nil)
        XCTAssertNil(store.useServer(Self.link))
        let desk = try Desk(meeting, Self.link, host, viewer: me)
        let c = Client(host, identity: me, store: store, target: Self.nowhere, sockets: meeting.factory)
        streams(c, host)
        XCTAssertNil(store.removeServer())
        XCTAssertTrue(until(5) { c.state.phase != .streaming && desk.over == 1 }, "\(c.log)")
    }

    func testInTheBackground() throws {
        let (host, _, _) = try paired(), meeting = Meeting(), desk = try Desk(meeting, Self.link, host, viewer: me)
        let c = Client(host, identity: me, store: try saved(host), target: Self.nowhere, sockets: meeting.factory)
        streams(c, host)
        c.link.enterBackground()
        c.link.leaveNow {}
        XCTAssertTrue(until(5) { c.state.phase == .paused && desk.over == 1 && meeting.open == 1 }, "\(c.log)")
        c.link.enterForeground()
        XCTAssertTrue(until(15) { c.phases.filter { $0 == .streaming }.count == 2 }, "\(c.log)")

        // Also a call that nobody has answered yet.
        c.link.close()
        XCTAssertTrue(until(5) { meeting.open == 1 })
        meeting.answer = .never
        let waits = Client(host, identity: me, store: try saved(host), target: Self.nowhere, sockets: meeting.factory)
        XCTAssertTrue(until(5) { meeting.rings == 3 })
        XCTAssertEqual(meeting.open, 2)
        waits.link.enterBackground()
        waits.link.leaveNow {}
        XCTAssertTrue(until(5) { waits.state.phase == .paused && meeting.open == 1 })
    }

    // MARK: The settings

    func testTheSettings() throws {
        let folder = FileManager.default.temporaryDirectory.appendingPathComponent("glide-away-\(UUID().uuidString)")
        defer { try? FileManager.default.removeItem(at: folder) }
        let store = ComputerStore(directory: folder)
        XCTAssertEqual(store.away, AwaySettings(), "nothing is set, and no server is known")
        for wrong in ["", "meet.example.org", "https://meet.example.org/", "https://meet.example.org/#KEY", "ftp://meet.example.org/#" + Self.key, "http://meet.example.org/#" + Self.key] {
            XCTAssertTrue(try XCTUnwrap(store.useServer(wrong), wrong).contains("https://meet.example.org/#KEY"))
        }
        XCTAssertFalse(FileManager.default.fileExists(atPath: store.awayURL.path))
        XCTAssertNil(store.useServer("  " + Self.link + "\n"))
        XCTAssertEqual(store.away.link?.name, "meet.example.org")
        XCTAssertEqual(try FileManager.default.attributesOfItem(atPath: store.awayURL.path)[.posixPermissions] as? Int, 0o600)

        // The switch keeps the link, and covers what other computers said, too.
        XCTAssertNil(store.turnAway(on: false))
        XCTAssertNil(store.away.link)
        XCTAssertNil(store.away.offers)
        XCTAssertNil(AwayRests.server(own: store.away, learned: Self.other))
        XCTAssertNil(store.turnAway(on: true))
        XCTAssertEqual(store.away.link?.text, Self.link)
        XCTAssertEqual(AwayRests.server(own: store.away, learned: Self.other)?.link.text, Self.other)

        XCTAssertNil(store.turnAway(on: false))
        XCTAssertNil(store.removeServer())
        XCTAssertTrue(store.away.off, "removing the link turns nothing on")
        XCTAssertNil(store.away.server)
        XCTAssertNil(store.useServer(Self.other))
        let reopened = ComputerStore(directory: folder)
        XCTAssertTrue(reopened.away.off, "saving a server keeps the switch off")
        XCTAssertNil(reopened.away.offers)
        XCTAssertNil(AwayRests.server(own: reopened.away, learned: Self.link))
        XCTAssertNil(reopened.turnAway(on: true))
        XCTAssertEqual(reopened.away.link?.text, Self.other)

        // A file that can't be read counts as off, and is never overwritten.
        try Data("{".utf8).write(to: store.awayURL)
        XCTAssertTrue(store.away.off)
        XCTAssertNotNil(store.turnAway(on: true))
        XCTAssertNotNil(store.useServer(Self.link))
        XCTAssertEqual(try Data(contentsOf: store.awayURL), Data("{".utf8))
    }

    func testUnpairingForgetsTheServer() throws {
        let (host, _, _) = try paired(), store = try saved(host)
        XCTAssertNotNil(pin(store, Self.nowhere)?.away)
        store.update { $0.forget(Self.nowhere) }
        XCTAssertFalse(String(decoding: try Data(contentsOf: store.url), as: UTF8.self).contains(Self.key))
    }
}

private final class Networks: @unchecked Sendable {
    private let lock = NSLock()
    private var all: [WakeNetwork] = []
    var now: [WakeNetwork] {
        get { lock.withLock { all } }
        set { lock.withLock { all = newValue } }
    }
}

private extension MockHost {
    func identity() throws -> Curve25519.KeyAgreement.PrivateKey {
        let hex = try String(contentsOf: folder.appendingPathComponent("key"), encoding: .utf8).trimmingCharacters(in: .whitespacesAndNewlines)
        return try .init(rawRepresentation: XCTUnwrap(Data(hex: hex)))
    }
}

/// A meeting point in memory, for one computer that waits and one that calls (docs/AWAY_PROTOCOL.md §3).
private final class Meeting: @unchecked Sendable {
    /// What happens to a call. `busy` and `notNow` come from the computer, `refuses` is the server's answer to the link's key.
    enum Answer { case yes, busy, notNow, nobody, never, refuses }

    final class Socket: CloudWebSocket, @unchecked Sendable {
        private let meeting: Meeting, calls: Bool, lock = NSLock()
        private var waiting: [WSMessage] = [], reader: ((Result<WSMessage, Error>) -> Void)?, closed = false
        var upgradeStatus: Int? { calls && meeting.answer == .refuses ? 401 : nil }
        var closeCode: Int? { nil }
        init(_ m: Meeting, calls: Bool) { (meeting, self.calls) = (m, calls) }

        func start() {
            if upgradeStatus != nil { return close(code: 0) }
            meeting.lock.withLock { if calls { meeting.viewer = self } else { meeting.host = self }; meeting.sockets += 1 }
            // Welcome: version 1, relays, no speed limit, no STUN server.
            hear(Data([0x10, 1, 1, 0, 0, 0, 0, 0]))
        }
        func send(_ m: WSMessage, completion: @escaping (Error?) -> Void) {
            if case let .binary(d) = m { meeting.pass(d, fromHost: !calls) }
            completion(nil)
        }
        func receive(_ completion: @escaping (Result<WSMessage, Error>) -> Void) {
            let now: Result<WSMessage, Error>? = lock.withLock {
                if closed { return .failure(CocoaError(.fileReadUnknown)) }
                if waiting.isEmpty { reader = completion; return nil }
                return .success(waiting.removeFirst())
            }
            if let now { completion(now) }
        }
        func close(code: Int) {
            let (r, first) = lock.withLock { () -> (((Result<WSMessage, Error>) -> Void)?, Bool) in
                defer { (closed, reader) = (true, nil) }
                return (reader, !closed)
            }
            if first, code != 0 { meeting.lock.withLock { meeting.sockets -= 1 } }
            r?(.failure(CocoaError(.fileReadUnknown)))
        }
        func hear(_ d: Data) {
            let r = lock.withLock { () -> ((Result<WSMessage, Error>) -> Void)? in
                defer { reader = nil }
                if reader == nil, !closed { waiting.append(.binary(d)) }
                return reader
            }
            r?(.success(.binary(d)))
        }
    }

    private let lock = NSLock()
    private var host: Socket?, viewer: Socket?, sockets = 0
    private var ringing = 0, bytes = 0, asked: [String] = [], does = Answer.yes

    var answer: Answer {
        get { lock.withLock { does } }
        set { lock.withLock { does = newValue } }
    }
    /// Connections that are open now.
    var open: Int { lock.withLock { sockets } }
    var rings: Int { lock.withLock { ringing } }
    /// Bytes of the tunnels' packets.
    var carried: Int { lock.withLock { bytes } }
    /// Where the viewer connected to, each time.
    var addresses: [String] { lock.withLock { asked } }

    /// For the viewer.
    var factory: CloudWebSocketFactory {
        { r in
            self.lock.withLock { self.asked.append(r.url?.absoluteString ?? "") }
            return Socket(self, calls: true)
        }
    }

    private func pass(_ d: Data, fromHost: Bool) {
        let (to, back, does) = lock.withLock { () -> (Socket?, Socket?, Answer) in
            if d.first == 0x02 { ringing += 1 }
            if d.first == 0x04 { bytes += d.count }
            return (fromHost ? viewer : host, fromHost ? host : viewer, self.does)
        }
        guard d.first != 0x01, !d.isEmpty else { return }
        if d.first == 0x02 {
            if does == .never { return }
            if does == .nobody { back?.hear(Data([0x05]) + d[1..<5] + [1]); return }
        }
        // The host's calls have the upper bit.
        var m = d
        m[4] ^= 0x80
        to?.hear(m)
    }
}

/// The computer's side of the meeting point: each call that comes about is a connection to the mock host.
private final class Desk: @unchecked Sendable {
    private let queue = DispatchQueue(label: "test.desk"), lock = NSLock()
    private let meeting: Meeting, port: UInt16
    private var line: AwayLine?, ended = 0
    /// Calls that are over.
    var over: Int { lock.withLock { ended } }

    init(_ meeting: Meeting, _ link: String, _ host: MockHost, viewer: Curve25519.KeyAgreement.PrivateKey) throws {
        (self.meeting, port) = (meeting, host.port)
        let at = try XCTUnwrap(AwayLink(link)), pair = try XCTUnwrap(AwayPair(host: host.identity(), viewer: viewer.publicKey.rawRepresentation)), box = pair.box(at: at.origin)
        let ready = DispatchSemaphore(value: 0)
        queue.sync {
            line = AwayLine.open(at, queue: queue, factory: { _ in Meeting.Socket(meeting, calls: false) }) { r in
                if case let .success(l) = r { l.wait(in: [box]) }
                ready.signal()
            }
            line?.onRing = { [weak self, weak line] call, b, sealed in if b == box, let self, let line { self.ring(line, call, pair, box, sealed) } }
        }
        XCTAssertEqual(ready.wait(timeout: .now() + 5), .success)
    }

    deinit { queue.async { [line] in line?.close() } }

    private func ring(_ line: AwayLine, _ call: UInt32, _ pair: AwayPair, _ box: Data, _ sealed: Data) {
        guard let nV = pair.openRing(box: box, sealed) else { return line.refuse(call) }
        func say(_ s: AwayPair.Status, _ nH: Data = Data()) { line.answer(call, pair.sealAnswer(box: box, viewer: nV, s, host: nH)) }
        switch meeting.answer {
        case .busy: say(.busy)
        case .notNow: say(.notNow)
        default:
            let nH = AwayPair.random(), c = AwayCarrier(line: line, call: call, viewer: false, keys: pair.tunnel(viewer: nV, host: nH))
            line.take(call) { c.hear($0) }
            say(.yes, nH)
            c.onOver { [weak self] in self?.lock.withLock { self?.ended += 1 } }
            c.connect(sessionQueue: queue2) { [port] a in
                guard let a else { return }
                let b = NWConnection(host: "127.0.0.1", port: .init(rawValue: port)!, using: SecureChannel.tcpParameters())
                b.start(queue: self.queue2)
                Self.pump(a, b)
                Self.pump(b, a)
            }
        }
    }
    private let queue2 = DispatchQueue(label: "test.desk.session")

    private static func pump(_ from: NWConnection, _ to: NWConnection) {
        from.receive(minimumIncompleteLength: 1, maximumLength: 64 << 10) { d, _, end, e in
            if end || e != nil {
                // The last bytes still go out.
                to.send(content: d, contentContext: .finalMessage, isComplete: true, completion: .contentProcessed { _ in to.cancel(); from.cancel() })
                return
            }
            to.send(content: d, completion: .contentProcessed { e in if e == nil { pump(from, to) } else { from.cancel() } })
        }
    }
}
