import CryptoKit
import Foundation
import GlideCore

/// Exercise the production engines with real provider randomness, including in release selftests.
func hybridHandshakeTests() throws {
    print("ordinary session negotiation:")
    typealias G = GlideHandshake
    let vk = Curve25519.KeyAgreement.PrivateKey(), hk = Curve25519.KeyAgreement.PrivateKey()
    let v2 = G.hostPreamble(version: 2, status: 0), v3 = G.hostPreamble(version: 3, status: 0)
    func viewer(_ suite: G.Suite = .session) -> G.Viewer { G.Viewer(suite, identity: vk, name: "viewer") }
    func accept(_ offer: Data, _ suite: G.Suite = .session) throws -> G.Host {
        try G.Host(suite, identity: hk, preamble: offer.prefix(24), msg1: offer.dropFirst(26))
    }
    func begin() throws -> (G.Viewer, G.Host, Data) {
        let v = viewer(), offer = v.firstFlight()
        let h = try accept(offer)
        guard offer.count == 58, h.selection == v3, let first = try v.readSelection(v3) else { throw G.HandshakeError.versionMismatch }
        return (v, h, Data(first.dropFirst(2)))
    }
    check(G.version == 2 && G.maxMessage == 1024 && G.hybridMsg1Size == 1216 && G.hybridMsg2Size == 1235,
          "application version and legacy caps stay fixed")
    let peers: [(G.Suite, G.Suite, UInt16)] = [(.session, .session, 3), (.legacySession, .session, 2), (.session, .legacySession, 2)]
    for (vs, hs, version) in peers {
        let v = viewer(vs), offer = v.firstFlight()
        let h = try accept(offer, hs)
        check(h.version == version && offer.count == 58 && offer[24] == 32 && offer[25] == 0, "highest common version and trial framing")
        if let selection = h.selection {
            guard let first = try v.readSelection(selection) else { throw G.HandshakeError.versionMismatch }
            check(selection.hex == "474c443203000000" && first.count == 1218 && first.prefix(2).hex == "c004"
                  && first.dropFirst(2).prefix(32) != offer.suffix(32), "standalone v3 reply and fresh XXhfs ephemeral")
            try h.readHybridMsg1(first.dropFirst(2))
        }
        let second = try h.writeMsg2(flags: G.hostFlagPairingOpen)
        if version == 2 {
            check(try second.prefix(8) == v2 && v.readSelection(second.prefix(8)) == nil, "XX uses the original offer and no extra flight")
        } else {
            check(second.count == 1237 && second.prefix(2).hex == "d304", "XXhfs msg2 has no repeated preamble")
        }
        let (hostKey, info) = try v.readMsg2(second.dropFirst(version == 2 ? 10 : 2), preambleVersion: version)
        check(hostKey == hk.publicKey.rawRepresentation && info.version == version && info.pairingOpen
              && info.commitment == G.commitment(h.nonce), "authenticated host revision, identity and commitment")
        let third = try v.writeMsg3(flags: G.viewerFlagPairRequest)
        let (viewerKey, peer) = try h.readMsg3(third.dropFirst(2))
        let ve = try v.finish(), he = try h.finish()
        check(viewerKey == vk.publicKey.rawRepresentation && peer.nonce == v.nonce && peer.pairRequest && peer.name == "viewer"
              && ve.sendKey == he.recvKey && ve.recvKey == he.sendKey && ve.handshakeHash == he.handshakeHash,
              "v\(vs.version) viewer / v\(hs.version) host agree on peer identity, pairing, transcript and split")
        check((try? h.finish()) == nil && (try? v.finish()) == nil, "cannot reset record counters by splitting twice")
    }

    var invalid = viewer().firstFlight()
    invalid[6] = 4
    check((try? accept(invalid)) == nil && (try? accept(invalid.dropLast())) == nil, "inverted range refused")
    check((try? accept(viewer().firstFlight().dropLast())) == nil, "trial msg1 must be exactly 32 bytes")
    for reply in [v3.dropLast(), v3 + Data([0]), G.hostPreamble(version: 4, status: 0), G.hostPreamble(status: 2), G.hostPreamble(status: 3)] {
        let v = viewer()
        do { _ = try v.readSelection(reply); check(false, "invalid or refused selection") } catch {}
        do { _ = try v.readSelection(v2); check(false, "no reduced retry after rejection") } catch {}
    }

    // Lowering max to 2 makes the host use a different XX prologue than the viewer.
    let down = viewer()
    var lowered = down.firstFlight()
    lowered[4] = 2
    let lowHost = try accept(lowered), lowReply = try lowHost.writeMsg2(flags: 0)
    _ = try down.readSelection(lowReply.prefix(8))
    check((try? down.readMsg2(lowReply.dropFirst(10), preambleVersion: 2)) == nil, "stripped offer breaks XX authentication")
    // The discarded trial public key is still authenticated by XXhfs.
    let changed = viewer()
    var altered = changed.firstFlight()
    altered[26] ^= 1
    let other = try accept(altered)
    guard let first = try changed.readSelection(v3) else { throw G.HandshakeError.versionMismatch }
    try other.readHybridMsg1(first.dropFirst(2))
    let second = try other.writeMsg2(flags: 0)
    check((try? changed.readMsg2(second.dropFirst(2), preambleVersion: 3)) == nil, "altered trial breaks XXhfs authentication")

    for size in [0, 32, 1024, 1215, 1217, 65535] {
        let h = try accept(viewer().firstFlight())
        check((try? h.readHybridMsg1(Data(count: size))) == nil && (try? h.writeMsg2(flags: 0)) == nil, "reject XXhfs msg1 length \(size)")
    }
    for badDH in [true, false] {
        let (_, h, message) = try begin()
        var bad = message
        if badDH { bad.replaceSubrange(0..<32, with: Data(count: 32)) }
        else { bad[32] = 0xff; bad[33] = 0xff } // first 12-bit coefficient out of range
        try h.readHybridMsg1(bad)
        check((try? h.writeMsg2(flags: 0)) == nil && (try? h.finish()) == nil, "reject low-order DH or noncanonical KEM key")
    }
    for offset in [0, 32, 1135, 1136, 1184, 1234, 1235] {
        let (v, h, message) = try begin()
        try h.readHybridMsg1(message)
        let good = Data(try h.writeMsg2(flags: 0).dropFirst(2))
        var bad = good
        if offset == good.count { bad.removeLast() } else { bad[offset] ^= 1 }
        check((try? v.readMsg2(bad, preambleVersion: 3)) == nil && v.host == nil && (try? v.writeMsg3(flags: 0)) == nil
              && (try? v.readMsg2(good, preambleVersion: 3)) == nil && (try? v.finish()) == nil, "reject damaged msg2 at \(offset) permanently")
    }
    let (v, h, msg1) = try begin()
    try h.readHybridMsg1(msg1)
    let msg2 = try h.writeMsg2(flags: 0)
    _ = try v.readMsg2(msg2.dropFirst(2), preambleVersion: 3)
    var msg3 = Data(try v.writeMsg3(flags: 0).dropFirst(2))
    msg3[0] ^= 1
    check((try? h.readMsg3(msg3)) == nil && h.viewerKey == nil && (try? h.finish()) == nil, "no authenticated viewer or keys after corrupt msg3")
    try fragmentedRelayHandshake()
    try legacyHostProbe()
}

/// Two production channels and bridges. Split even the u16 frame headers across WebSocket
/// messages so the receiver cannot rely on any correspondence between frames and TCP reads.
private func fragmentedRelayHandshake() throws {
    let a = FakeSocket(), b = FakeSocket(), q = DispatchQueue(label: "selftest.handshake.relay")
    let viewerBridge = RelayBridge(socket: a), hostBridge = RelayBridge(socket: b)
    defer { viewerBridge.close(); hostBridge.close() }
    let vk = Curve25519.KeyAgreement.PrivateKey(), hk = Curve25519.KeyAgreement.PrivateKey()
    let lock = NSLock()
    var host: SecureChannel.HostAccepted?, viewer: SecureChannel.ViewerConnected?
    var admissions = 0, hostVersion: UInt16?
    var now: TimeInterval = 0
    hostBridge.start(sessionQueue: q) { connection in
        let channel = SecureChannel(connection: connection, queue: q)
        channel.clock = { lock.withLock { now } }
        channel.acceptHandshake(identity: hk, admission: {
            lock.withLock { admissions += 1 }
            return (0, 0)
        }, refreshFlags: {
            lock.withLock { now = 10 } // exclude the time spent waiting for XXhfs msg1
            return 0
        }) { result in
            lock.withLock {
                hostVersion = channel.handshakeVersion
                host = try? result.get()
            }
        }
    }
    viewerBridge.start(sessionQueue: q) { connection in
        let channel = SecureChannel(connection: connection, queue: q)
        channel.performHandshake(identity: vk, name: "relay", pinned: hk.publicKey.rawRepresentation) { result in
            lock.withLock { viewer = try? result.get() }
        }
    }
    for socket in [a, b] { socket.pushText(#"{"type":"peer_joined"}"#) }
    func forward(_ source: FakeSocket, _ destination: FakeSocket, from offset: Int, count: Int) throws {
        guard waitUntil(15, { source.sentBinary.count >= offset + count }) else { throw WireError.truncated }
        let bytes = source.sentBinary
        guard bytes.count == offset + count else { throw WireError.malformed("unexpected flight length") }
        destination.push(.success(.binary(bytes.subdata(in: offset..<offset + 1))))
        for i in stride(from: offset + 1, to: bytes.count, by: 97) {
            destination.push(.success(.binary(bytes.subdata(in: i..<min(i + 97, bytes.count)))))
        }
    }
    try forward(a, b, from: 0, count: 58)
    try forward(b, a, from: 0, count: 8)
    try forward(a, b, from: 58, count: 1218)
    try forward(b, a, from: 8, count: 1237)
    lock.withLock { now = 10.25 }
    try forward(a, b, from: 58 + 1218, count: 2 + 64 + 35 + "relay".utf8.count)
    let ok = waitUntil { lock.withLock { host != nil && viewer != nil } }
    check(ok && lock.withLock {
        admissions == 1 && host?.rttUs == 250_000 && hostVersion == 3 && viewer?.hostInfo.version == 3 && viewer?.pairing == false
            && host?.viewerKey == vk.publicKey.rawRepresentation && host?.handshakeHash == viewer?.handshakeHash
    }, "fragmented Cloud relay carries v3 through a single admission and the pinned viewer authenticates")
}

/// A v2-only host answers the same 3/2 offer sent by glide-probe and the WayRace lanes.
/// A winning lane must prove the pinned host key before releasing the viewer's msg3.
private func legacyHostProbe() throws {
    let socket = FakeSocket(), q = DispatchQueue(label: "selftest.handshake.legacy")
    let bridge = RelayBridge(socket: socket)
    defer { bridge.close() }
    let vk = Curve25519.KeyAgreement.PrivateKey(), hk = Curve25519.KeyAgreement.PrivateKey()
    let lock = NSLock()
    var resume: (() -> Void)?, connected: SecureChannel.ViewerConnected?
    bridge.start(sessionQueue: q) { conn in
        let channel = SecureChannel(connection: conn, queue: q)
        channel.performHandshake(identity: vk, name: "probe", pinned: hk.publicKey.rawRepresentation, proved: { go in
            lock.withLock { resume = go }
        }) { result in lock.withLock { connected = try? result.get() } }
    }
    socket.pushText(#"{"type":"peer_joined"}"#)
    guard waitUntil(15, { socket.sentBinary.count == 58 }) else { throw WireError.truncated }
    let offer = socket.sentBinary
    check(offer.prefix(24) == GlideHandshake.clientPreamble(), "the probe always offers 3/2")
    let legacy = try GlideHandshake.Host(.legacySession, identity: hk, preamble: offer.prefix(24), msg1: offer.dropFirst(26))
    let second = try legacy.writeMsg2(flags: 0)
    for byte in second { socket.push(.success(.binary(Data([byte])))) }
    guard waitUntil(15, { lock.withLock { resume != nil } }), let go = lock.withLock({ resume }) else { throw WireError.truncated }
    check(socket.sentBinary.count == 58, "the viewer withholds its identity until the lane wins")
    q.async { go() }
    guard waitUntil(15, { socket.sentBinary.count == 58 + 2 + 64 + 35 + "probe".utf8.count && lock.withLock { connected != nil } }) else {
        throw WireError.truncated
    }
    let (key, _) = try legacy.readMsg3(socket.sentBinary.dropFirst(60))
    let keys = try legacy.finish()
    check(key == vk.publicKey.rawRepresentation && lock.withLock {
        connected?.hostInfo.version == 2 && connected?.handshakeHash == keys.handshakeHash
    }, "a current viewer authenticates a pinned legacy host over a fragmented stream")
}
