import CryptoKit
import Foundation

/// One inner connection to a PC's broker, viewer side (docs/PROTOCOL.md §10.2–10.4): handshake,
/// pairing, and which message counts in which phase. Sans-IO: bytes and the time go in, `Event`s
/// come out. Used once. The bytes pass through the ordinary Glide on the PC, which isn't trusted.
public final class SecureLink {
    /// Why the connection is over.
    public enum End: Error, Equatable, Sendable {
        /// The relay or the broker ended it, or it was silent for too long.
        case dropped
        /// Bytes or messages that don't belong here.
        case broken
        case versions
        /// The broker's key isn't the stored one.
        case otherKey
        /// The set-up window isn't open on the PC. Before msg3, so it isn't an attempt.
        case windowClosed
        /// AuthResult other than 0.
        case refused(UInt8)
        /// The person said that the codes differ, or stopped.
        case notConfirmed
        /// The broker's key couldn't be saved here.
        case notSaved
    }

    public enum Event: Equatable, Sendable {
        case send(Data)
        /// msg3 of a pairing goes out now: from here on this is an attempt.
        case attempt
        /// Show this code. The person types it at the PC.
        case code(UInt32)
        /// The PC says that the typed code fits, which proves nothing. Ask for Ctrl+Alt+Del on the
        /// PC and whether the same code shows there.
        case compare(UInt32)
        /// The first `Screen` has arrived: the connection is running, and a pairing is done.
        case running
        case message(SecureFromBroker)
    }

    /// The broker's preamble and msg2.
    static let handshakeTime: TimeInterval = 5
    /// Longer than the broker's own 60 s, so that its answer arrives first.
    static let typingTime: TimeInterval = 70
    static let comparingTime: TimeInterval = 120
    /// For the first `Screen`, and for PairReveal.
    static let answerTime: TimeInterval = 5
    static let silence: TimeInterval = 15

    enum Phase: Equatable { case hello, revealing, typing, comparing, starting, running, over }

    private(set) var phase = Phase.hello
    public let pairing: Bool
    private let storedKey: Data?
    private let hs: GlideHandshake.Viewer
    private var input = Data()
    private var until: TimeInterval
    private var seal: RecordCipher?
    private var open: RecordCipher?
    private var hash = Data()
    private var code: UInt32 = 0
    /// The broker's key, from msg2.
    public private(set) var brokerKey: Data?

    public init(identity: Curve25519.KeyAgreement.PrivateKey, name: String, storedKey: Data?, pairing: Bool, now: TimeInterval) {
        precondition(pairing || storedKey != nil)
        self.pairing = pairing
        self.storedKey = storedKey
        hs = GlideHandshake.Viewer(.secure, identity: identity, name: name)
        until = now + Self.handshakeTime
    }

    public func start() -> [Event] { [.send(hs.firstFlight())] }

    public var isRunning: Bool { phase == .running }

    /// Bytes from the relay, in any pieces. After a throw the connection is over.
    public func receive(_ bytes: Data, now: TimeInterval) throws -> [Event] {
        guard phase != .over else { return [] }
        input.append(bytes)
        var out: [Event] = []
        do { while try step(now, &out) {} } catch let e as End { phase = .over; throw Failed(end: e, before: out) } catch {
            phase = .over
            throw Failed(end: .broken, before: out)
        }
        return out
    }

    /// The end of a connection, with what still happened before it.
    public struct Failed: Error { public let end: End; public let before: [Event] }

    /// Call it a few times a second. Not nil: the connection is over.
    public func tick(_ now: TimeInterval) -> End? {
        guard phase != .over, now >= until else { return nil }
        let end: End = phase == .comparing ? .notConfirmed : .dropped
        phase = .over
        return end
    }

    public func message(_ m: SecureToBroker) -> Data? {
        guard phase == .running else { return nil }
        return seal!.seal(m.encoded)
    }

    /// The person compared the code on the PC's Ctrl+Alt+Del screen. `store` saves the broker's key;
    /// nothing before this may do that.
    public func confirm(_ same: Bool, now: TimeInterval, store: (Data) -> Bool) -> (send: Data?, end: End?) {
        guard phase == .comparing, let brokerKey else { return (nil, nil) }
        let saved = same && store(brokerKey)
        let answer = seal!.seal(SecureToBroker.pairConfirm(saved).encoded)
        guard saved else {
            phase = .over
            return (answer, same ? .notSaved : .notConfirmed)
        }
        phase = .starting
        until = now + Self.answerTime
        return (answer, nil)
    }

    private func take(_ n: Int) -> Data {
        let d = Data(input.prefix(n))
        input = Data(input.dropFirst(n))
        return d
    }

    private func step(_ now: TimeInterval, _ out: inout [Event]) throws -> Bool {
        if phase == .hello {
            let pre = GlideHandshake.hostPreambleSize
            guard input.count >= pre else { return false }
            do { _ = try GlideHandshake.parseHostPreamble(input.prefix(pre), suite: .secure) } catch GlideHandshake.HandshakeError.status { throw End.versions }
            guard input.count >= pre + 2 else { return false }
            let n = Int(input[pre]) | Int(input[pre + 1]) << 8
            guard n <= GlideHandshake.maxMessage else { throw End.broken }
            guard input.count >= pre + 2 + n else { return false }
            try second(take(pre + 2 + n).dropFirst(pre + 2), now, &out)
            return true
        }
        guard phase != .over, input.count >= 4 else { return false }
        let n = Int(input[0]) | Int(input[1]) << 8 | Int(input[2]) << 16 | Int(input[3]) << 24
        guard n <= SecureWire.maxFromBroker else { throw End.broken }
        guard input.count >= 4 + n else { return false }
        let m = try SecureFromBroker.decode(try open!.open(take(4 + n).dropFirst(4)))
        try handle(m, now, &out)
        return true
    }

    private func second(_ msg2: Data, _ now: TimeInterval, _ out: inout [Event]) throws {
        let (key, info) = try hs.readMsg2(Data(msg2), preambleVersion: GlideHandshake.Suite.secure.version)
        // Before msg3: a broker that isn't ours learns nothing about this viewer.
        guard storedKey == nil || storedKey == key else { throw End.otherKey }
        guard !pairing || info.pairingOpen else { throw End.windowClosed }
        brokerKey = key
        if pairing { out.append(.attempt) }
        out.append(.send(try hs.writeMsg3(flags: pairing ? GlideHandshake.viewerFlagPairRequest : 0)))
        let est = try hs.finish()
        (seal, open, hash) = (RecordCipher(key: est.sendKey), RecordCipher(key: est.recvKey), est.handshakeHash)
        phase = pairing ? .revealing : .starting
        until = now + Self.answerTime
    }

    /// The table in §10.2: a message that isn't listed for the phase ends the connection.
    private func handle(_ m: SecureFromBroker, _ now: TimeInterval, _ out: inout [Event]) throws {
        switch (phase, m) {
        case let (.revealing, .pairReveal(nonce)):
            guard GlideHandshake.commitment(nonce, suite: .secure) == hs.host?.commitment else { throw End.broken }
            code = GlideHandshake.sasCode(handshakeHash: hash, viewerNonce: hs.nonce, hostNonce: nonce, suite: .secure)
            phase = .typing
            until = now + Self.typingTime
            out.append(.code(code))
        case (.typing, .authResult(0)):
            phase = .comparing
            until = now + Self.comparingTime
            out.append(.compare(code))
        case let (.revealing, .authResult(c)) where c != 0, let (.typing, .authResult(c)) where c != 0, let (.starting, .authResult(c)) where c != 0:
            throw End.refused(c)
        case (.starting, .screen):
            phase = .running
            until = now + Self.silence
            out += [.running, .message(m)]
        case (.running, .authResult), (.running, .pairReveal):
            throw End.broken
        case (.running, _):
            until = now + Self.silence
            out.append(.message(m))
        default:
            throw End.broken
        }
    }
}
