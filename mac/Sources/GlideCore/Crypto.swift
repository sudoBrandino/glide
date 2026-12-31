import CryptoKit
import Foundation

/// Glide session handshake (docs/PROTOCOL.md §1–2): version preambles, Noise XX or XXhfs,
/// the pairing commitment and the Short Authentication String. Sans-IO engines for both roles:
/// `GlideHandshake.Host` (responder, glide-host) and `GlideHandshake.Viewer` (initiator,
/// glide-probe and tests). `SecureChannel` does the I/O.
public enum GlideHandshake {
    public static let magic = Data("GLD2".utf8)
    /// v1 (password) magic: only recognized to answer v1 peers with a clear error.
    public static let magicV1 = Data("GLD1".utf8)
    /// Application protocol, independent of the session handshake revision.
    public static let version: UInt16 = 2
    public static let legacyVersion: UInt16 = 2
    public static let hybridVersion: UInt16 = 3
    public static let clientPreambleSize = 24
    public static let hostPreambleSize = 8
    /// Only the two fixed-size XXhfs frames can exceed the ordinary handshake limit.
    public static let maxMessage = 1024
    public static let hybridMsg1Size = Noise.dhLen + GlideMLKEM768.publicKeySize
    public static let hybridMsg2Size = Noise.dhLen + GlideMLKEM768.ciphertextSize + Noise.tagLen
        + Noise.dhLen + Noise.tagLen + 35 + Noise.tagLen
    /// v1 sizes (ClientHandshake / HostHandshake).
    public static let v1ClientSize = 54
    public static let v1HostSize = 70
    public static let maxName = 255

    // HostPreamble.status
    public static let statusOK: UInt16 = 0
    public static let statusUnsupportedVersion: UInt16 = 1
    public static let statusPaused: UInt16 = 2
    public static let statusRateLimited: UInt16 = 3

    /// msg2 flags: the host's pairing window is open.
    public static let hostFlagPairingOpen: UInt8 = 1
    /// msg3 flags: the viewer asks to pair.
    public static let viewerFlagPairRequest: UInt8 = 1

    /// What tells one kind of Glide handshake from another. Nothing made with one suite is valid in
    /// another: magic, Noise prologue and labels all differ.
    public struct Suite: Sendable {
        public let magic: Data
        public let version: UInt16
        let minimum: UInt16
        /// Comes before the ClientPreamble in the Noise prologue.
        let prologue: Data
        let commitLabel: Data
        let sasLabel: Data

        /// The ordinary session (§1–2).
        public static let session = Suite(magic: GlideHandshake.magic, version: hybridVersion, minimum: legacyVersion, prologue: Data(),
                                          commitLabel: Data("glide-v2 pair commit".utf8), sasLabel: Data("glide-v2 sas".utf8))
        /// Explicit old peers in the package's interoperability tests.
        package static let legacySession = Suite(magic: session.magic, version: legacyVersion, minimum: legacyVersion,
                                                prologue: session.prologue, commitLabel: session.commitLabel, sasLabel: session.sasLabel)
        /// The inner connection of secure screens (§10.2).
        public static let secure = Suite(magic: Data("GLS1".utf8), version: 1, minimum: 1, prologue: Data("glide secure screens v1".utf8),
                                         commitLabel: Data("glide-secure-v1 pair commit".utf8), sasLabel: Data("glide-secure-v1 sas".utf8))
    }

    public enum HandshakeError: Error, CustomStringConvertible, Equatable {
        case noise(Noise.NoiseError)
        /// Not Glide v2. `v1` = the peer sent the v1 magic.
        case badMagic(v1: Bool)
        case status(version: UInt16, status: UInt16)
        case malformed(String)
        case versionMismatch
        public var description: String {
            switch self {
            case .noise(let e): return "\(e)"
            case .badMagic(true): return "peer speaks Glide protocol v1"
            case .badMagic(false): return "peer is not speaking the Glide protocol"
            case let .status(v, s) where s == statusUnsupportedVersion: return "unsupported handshake version \(v)"
            case let .status(_, s): return "handshake refused (status \(s))"
            case .malformed(let s): return "malformed handshake: \(s)"
            case .versionMismatch: return "handshake version mismatch"
            }
        }
    }

    public static func clientPreamble(_ suite: Suite = .session) -> Data {
        var w = ByteWriter(capacity: clientPreambleSize)
        w.bytes(suite.magic); w.u16(suite.version); w.u16(suite.minimum); w.bytes(Data(count: 16))
        return w.data
    }

    public static func hostPreamble(_ suite: Suite = .session, version: UInt16? = nil, status: UInt16) -> Data {
        var w = ByteWriter(capacity: hostPreambleSize)
        w.bytes(suite.magic); w.u16(version ?? suite.version); w.u16(status)
        return w.data
    }

    /// Host side: (max, min) versions of a ClientPreamble.
    public static func parseClientPreamble(_ p: Data, suite: Suite = .session) throws -> (max: UInt16, min: UInt16) {
        guard p.count == clientPreambleSize else { throw HandshakeError.malformed("client preamble length") }
        var r = ByteReader(p)
        let m = try r.bytes(4)
        guard m == suite.magic else { throw HandshakeError.badMagic(v1: m == magicV1) }
        let mx = try r.u16(), mn = try r.u16()
        guard mn > 0, mn <= mx else { throw HandshakeError.malformed("version range") }
        return (mx, mn)
    }

    /// Viewer side: the negotiated version (status must be 0).
    public static func parseHostPreamble(_ p: Data, suite: Suite = .session) throws -> UInt16 {
        guard p.count == hostPreambleSize else { throw HandshakeError.malformed("host preamble length") }
        var r = ByteReader(p)
        let m = try r.bytes(4)
        guard m == suite.magic else { throw HandshakeError.badMagic(v1: m == magicV1) }
        let v = try r.u16(), st = try r.u16()
        guard st == statusOK else { throw HandshakeError.status(version: v, status: st) }
        guard (suite.minimum...suite.version).contains(v) else { throw HandshakeError.status(version: v, status: statusUnsupportedVersion) }
        return v
    }

    /// Use the same framing rules before a read allocates a body and before each write.
    enum FrameSize {
        case ordinary, exact(Int)
        static let trial = FrameSize.exact(Noise.dhLen)
        static let hybridFirst = FrameSize.exact(hybridMsg1Size)
        static func second(_ version: UInt16) -> FrameSize {
            version == hybridVersion ? .exact(hybridMsg2Size) : .ordinary
        }

        func check(_ n: Int) throws {
            switch self {
            case .ordinary where (1...maxMessage).contains(n): return
            case .exact(let size) where n == size: return
            default: throw HandshakeError.malformed("handshake message length")
            }
        }

        func encode(_ message: Data) throws -> Data {
            try check(message.count)
            return GlideHandshake.frame(message)
        }
    }

    /// `u16 length || message`.
    public static func frame(_ m: Data) -> Data {
        var w = ByteWriter(capacity: m.count + 2)
        w.u16(UInt16(m.count)); w.bytes(m)
        return w.data
    }

    /// The 70-byte reply a v2 host sends a v1 viewer: v1 magic with version 2, so the v1 viewer
    /// reports "unsupported protocol version 2" instead of a crypto failure.
    public static func v1Rejection() -> Data {
        var w = ByteWriter(capacity: v1HostSize)
        w.bytes(magicV1); w.u16(legacyVersion); w.bytes(Data(count: v1HostSize - 6))
        return w.data
    }

    public static func commitment(_ nH: Data, suite: Suite = .session) -> Data { Data(SHA256.hash(data: suite.commitLabel + nH)) }

    /// The 6-digit Short Authentication String (0…999999).
    public static func sasCode(handshakeHash h: Data, viewerNonce nV: Data, hostNonce nH: Data, suite: Suite = .session) -> UInt32 {
        let d = Data(SHA256.hash(data: suite.sasLabel + h + nV + nH))
        let x = UInt32(d[0]) << 24 | UInt32(d[1]) << 16 | UInt32(d[2]) << 8 | UInt32(d[3])
        return x % 1_000_000
    }

    /// "123 456".
    public static func sasText(_ code: UInt32) -> String { String(format: "%03u %03u", code / 1000, code % 1000) }

    /// Display fingerprint: first 8 bytes of SHA-256(public key), "aaaa bbbb cccc dddd".
    public static func fingerprint(_ pub: Data) -> String {
        let h = Data(SHA256.hash(data: pub)).prefix(8).hex
        return stride(from: 0, to: 16, by: 4).map { i in
            String(h[h.index(h.startIndex, offsetBy: i) ..< h.index(h.startIndex, offsetBy: i + 4)])
        }.joined(separator: " ")
    }

    public static func randomBytes(_ n: Int) -> Data {
        var d = Data(count: n)
        let rc = d.withUnsafeMutableBytes { SecRandomCopyBytes(kSecRandomDefault, n, $0.baseAddress!) }
        precondition(rc == errSecSuccess)
        return d
    }

    /// msg2 payload.
    public struct HostInfo: Equatable {
        public var version: UInt16
        public var flags: UInt8
        public var commitment: Data
        public init(version: UInt16, flags: UInt8, commitment: Data) { self.version = version; self.flags = flags; self.commitment = commitment }
        public var encoded: Data { var w = ByteWriter(); w.u16(version); w.u8(flags); w.bytes(commitment); return w.data }
        public static func decode(_ d: Data) throws -> HostInfo {
            guard d.count >= 35 else { throw HandshakeError.malformed("short msg2 payload") }
            var r = ByteReader(d)
            return HostInfo(version: try r.u16(), flags: try r.u8(), commitment: try r.bytes(32))
        }
        public var pairingOpen: Bool { flags & hostFlagPairingOpen != 0 }
    }

    /// msg3 payload.
    public struct ViewerInfo: Equatable {
        public var flags: UInt8
        public var nonce: Data
        public var name: String
        public init(flags: UInt8, nonce: Data, name: String) { self.flags = flags; self.nonce = nonce; self.name = name }
        public var encoded: Data {
            var n = Data(name.utf8.prefix(maxName))
            while !n.isEmpty && String(data: n, encoding: .utf8) == nil { n.removeLast() }
            var w = ByteWriter(); w.u8(flags); w.bytes(nonce); w.u16(UInt16(n.count)); w.bytes(n)
            return w.data
        }
        public static func decode(_ d: Data) throws -> ViewerInfo {
            guard d.count >= 35 else { throw HandshakeError.malformed("short msg3 payload") }
            var r = ByteReader(d)
            let f = try r.u8(), n = try r.bytes(32)
            let len = Int(try r.u16())
            guard r.remaining >= len else { throw HandshakeError.malformed("truncated viewer name") }
            return ViewerInfo(flags: f, nonce: n, name: String(decoding: try r.bytes(len), as: UTF8.self))
        }
        public var pairRequest: Bool { flags & viewerFlagPairRequest != 0 }
    }

    /// Keys and hash after a completed handshake.
    public struct Established {
        public let sendKey: SymmetricKey
        public let recvKey: SymmetricKey
        public let handshakeHash: Data
        public let remoteStatic: Data
    }

    /// Clear the exchange on *any* error, including framing and payload errors after
    /// Noise authentication. A caller cannot resume a failed offer or split its keys.
    private final class Exchange {
        var current: Noise.HandshakeXX?

        init(_ hs: Noise.HandshakeXX) { current = hs }

        func use<T>(_ operation: (Noise.HandshakeXX) throws -> T) throws -> T {
            guard let current else { throw HandshakeError.noise(.state) }
            do { return try operation(current) }
            catch {
                self.current = nil
                if let e = error as? Noise.NoiseError { throw HandshakeError.noise(e) }
                throw error
            }
        }

        func finish() throws -> Established {
            try use { hs in
                let (s, r) = try hs.split()
                guard let send = s.key, let recv = r.key, let remote = hs.rs else { throw Noise.NoiseError.state }
                current = nil
                return Established(sendKey: SymmetricKey(data: send), recvKey: SymmetricKey(data: recv),
                                   handshakeHash: hs.handshakeHash, remoteStatic: remote)
            }
        }
    }

    /// Host (responder) engine.
    public final class Host {
        private let suite: Suite
        private let exchange: Exchange
        public let version: UInt16
        /// When present, write these eight bytes alone before waiting for XXhfs msg1.
        public let selection: Data?
        /// The host's pairing nonce n_h (committed in msg2, revealed in PairReveal).
        public let nonce: Data
        public private(set) var viewer: ViewerInfo?
        public private(set) var viewerKey: Data?

        /// Validates ClientPreamble + trial msg1 (unframed) and selects the highest common version.
        public init(_ suite: Suite = .session, identity: Curve25519.KeyAgreement.PrivateKey, preamble: Data, msg1: Data,
                    ephemeral: Curve25519.KeyAgreement.PrivateKey? = nil, nonce: Data? = nil) throws {
            self.suite = suite
            let (mx, mn) = try parseClientPreamble(preamble, suite: suite)
            version = min(mx, suite.version)
            guard version >= max(mn, suite.minimum) else {
                throw HandshakeError.status(version: suite.version, status: statusUnsupportedVersion)
            }
            try FrameSize.trial.check(msg1.count)
            self.nonce = nonce ?? randomBytes(32)
            if version == hybridVersion {
                let reply = hostPreamble(suite, version: version, status: statusOK)
                selection = reply
                let prologue = preamble + frame(msg1) + reply
                exchange = Exchange(Noise.HandshakeXX(initiator: false, s: identity, prologue: prologue, ephemeral: ephemeral, hybrid: true))
            } else {
                selection = nil
                exchange = Exchange(Noise.HandshakeXX(initiator: false, s: identity, prologue: suite.prologue + preamble, ephemeral: ephemeral))
                _ = try exchange.use { try $0.readMessage(msg1) }
            }
        }

        public func readHybridMsg1(_ msg1: Data) throws {
            try exchange.use { hs in
                guard selection != nil, hs.step == 0 else { throw Noise.NoiseError.state }
                try FrameSize.hybridFirst.check(msg1.count)
                guard try hs.readMessage(msg1).isEmpty else { throw HandshakeError.malformed("msg1 payload must be empty") }
            }
        }

        /// In XXhfs the preamble was already sent. In XX it precedes frame(msg2).
        public func writeMsg2(flags: UInt8) throws -> Data {
            try exchange.use { hs in
                let p = HostInfo(version: version, flags: flags, commitment: commitment(nonce, suite: suite)).encoded
                let prefix = selection == nil ? hostPreamble(suite, version: version, status: statusOK) : Data()
                return try prefix + FrameSize.second(version).encode(hs.writeMessage(p))
            }
        }

        /// Processes msg3 (unframed): the viewer's static key and info.
        @discardableResult
        public func readMsg3(_ m: Data) throws -> (key: Data, info: ViewerInfo) {
            try exchange.use { hs in
                guard hs.step == 2 else { throw Noise.NoiseError.state }
                try FrameSize.ordinary.check(m.count)
                let info = try ViewerInfo.decode(hs.readMessage(m))
                guard let key = hs.rs else { throw Noise.NoiseError.state }
                viewer = info
                viewerKey = key
                return (key, info)
            }
        }

        public func finish() throws -> Established { try exchange.finish() }
    }

    /// Viewer (initiator) engine.
    public final class Viewer {
        private let suite: Suite
        private let identity: Curve25519.KeyAgreement.PrivateKey
        private let exchange: Exchange
        private let offer: Data
        private let name: String
        public let nonce: Data
        public private(set) var selectedVersion: UInt16?
        public private(set) var host: HostInfo?

        public init(_ suite: Suite = .session, identity: Curve25519.KeyAgreement.PrivateKey, name: String,
                    ephemeral: Curve25519.KeyAgreement.PrivateKey? = nil, nonce: Data? = nil) {
            self.suite = suite
            self.identity = identity
            let preamble = clientPreamble(suite)
            let trial = Noise.HandshakeXX(initiator: true, s: identity, prologue: suite.prologue + preamble, ephemeral: ephemeral)
            // The first unkeyed XX write is infallible. It contains only the fresh X25519 key.
            offer = preamble + (try! FrameSize.trial.encode(trial.writeMessage()))
            exchange = Exchange(trial)
            self.nonce = nonce ?? randomBytes(32)
            self.name = name
            if suite.magic == Suite.secure.magic { selectedVersion = suite.version }
        }

        /// ClientPreamble || frame(msg1).
        public func firstFlight() -> Data { offer }

        /// Process the complete host preamble exactly once. Only v3 needs another write.
        public func readSelection(_ reply: Data) throws -> Data? {
            try exchange.use { _ in
                guard selectedVersion == nil else { throw Noise.NoiseError.state }
                let v = try parseHostPreamble(reply, suite: suite)
                selectedVersion = v
                guard v == hybridVersion else { return nil }
                let hs = Noise.HandshakeXX(initiator: true, s: identity, prologue: offer + reply, hybrid: true)
                exchange.current = hs
                return try FrameSize.hybridFirst.encode(hs.writeMessage())
            }
        }

        public func readMsg2(_ m: Data, preambleVersion: UInt16) throws -> (key: Data, info: HostInfo) {
            try exchange.use { hs in
                guard selectedVersion == preambleVersion else { throw HandshakeError.versionMismatch }
                try FrameSize.second(preambleVersion).check(m.count)
                let info = try HostInfo.decode(hs.readMessage(m))
                guard info.version == preambleVersion else { throw HandshakeError.versionMismatch }
                guard let key = hs.rs else { throw Noise.NoiseError.state }
                host = info
                return (key, info)
            }
        }

        /// frame(msg3).
        public func writeMsg3(flags: UInt8) throws -> Data {
            try exchange.use { hs in
                guard host != nil else { throw Noise.NoiseError.state }
                return try FrameSize.ordinary.encode(hs.writeMessage(ViewerInfo(flags: flags, nonce: nonce, name: name).encoded))
            }
        }

        public func finish() throws -> Established { try exchange.finish() }
    }
}

/// One direction of the encrypted record stream (docs/PROTOCOL.md §2): Noise transport keys,
/// nonce = 4 zero bytes || u64 LE counter, empty AAD, u32 length prefix. Not thread-safe.
public final class RecordCipher {
    public static let maxRecord = 32 * 1024 * 1024
    private let key: SymmetricKey
    public private(set) var counter: UInt64 = 0

    public init(key: SymmetricKey) { self.key = key }

    /// Returns a full record: u32 length prefix + ciphertext + tag.
    public func seal(_ plaintext: Data) -> Data {
        let box = try! ChaChaPoly.seal(plaintext, using: key, nonce: Noise.nonce(counter))
        counter += 1
        let body = box.combined.dropFirst(12)
        var out = Data(capacity: 4 + body.count)
        var leLen = UInt32(body.count).littleEndian
        withUnsafeBytes(of: &leLen) { out.append($0.baseAddress!.assumingMemoryBound(to: UInt8.self), count: 4) }
        out.append(body)
        return out
    }

    /// Encrypts one plaintext into its 4-byte LE length prefix and zero-copy ciphertext+tag slice
    /// so `SecureChannel.send` can transmit both in one `NWConnection.batch` without copying the body.
    public func sealParts(_ plaintext: Data) -> (header: Data, body: Data) {
        let box = try! ChaChaPoly.seal(plaintext, using: key, nonce: Noise.nonce(counter))
        counter += 1
        let body = box.combined.dropFirst(12)
        var leLen = UInt32(body.count).littleEndian
        let header = withUnsafeBytes(of: &leLen) { Data($0) }
        return (header, body)
    }

    /// `body` is the record body after the length prefix (ciphertext + tag).
    public func open(_ body: Data) throws -> Data {
        guard body.count >= 17 else { throw WireError.truncated }
        guard body.count <= Self.maxRecord else { throw WireError.recordTooLarge(body.count) }
        guard counter < UInt64.max else { throw WireError.closed }
        let split = body.endIndex - 16
        let ct = body[body.startIndex ..< split]
        let tag = body[split ..< body.endIndex]
        do {
            let box = try ChaChaPoly.SealedBox(nonce: Noise.nonce(counter), ciphertext: ct, tag: tag)
            let pt = try ChaChaPoly.open(box, using: key)
            counter += 1
            return pt
        } catch {
            throw WireError.decryptFailed
        }
    }
}
