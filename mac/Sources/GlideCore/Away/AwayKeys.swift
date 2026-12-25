import CryptoKit
import Foundation

/// What two paired computers derive from their pinned keys, and the ring and its answer
/// (docs/AWAY_PROTOCOL.md §2; why this second use of the keys is safe: docs/design/AWAY.md).
public struct AwayPair: Sendable {
    public enum Status: Equatable, Sendable { case yes, busy, notNow }

    public struct TunnelKeys: Sendable {
        public let v2h: SymmetricKey, h2v: SymmetricKey
    }

    static let version: UInt8 = 1
    static let maxSealed = 512
    /// Of a call: 16 random bytes from each side.
    static let randomSize = 16
    static func random() -> Data { Data((0..<randomSize).map { _ in UInt8.random(in: 0...255) }) }

    let secret: SymmetricKey, ringKey: SymmetricKey, answerKey: SymmetricKey

    /// On the viewer. nil when `host` is a key of low order, which would give everybody the same secret.
    public init?(viewer own: Curve25519.KeyAgreement.PrivateKey, host: Data) {
        self.init(own, other: host, host: host, viewer: own.publicKey.rawRepresentation)
    }
    /// On the host. nil as above.
    public init?(host own: Curve25519.KeyAgreement.PrivateKey, viewer: Data) {
        self.init(own, other: viewer, host: own.publicKey.rawRepresentation, viewer: viewer)
    }

    private init?(_ own: Curve25519.KeyAgreement.PrivateKey, other: Data, host: Data, viewer: Data) {
        // CryptoKit throws on an all-zero result; looked at here too, since everything rests on it.
        guard let key = try? Curve25519.KeyAgreement.PublicKey(rawRepresentation: other),
              let shared = try? own.sharedSecretFromKeyAgreement(with: key),
              shared.withUnsafeBytes({ b in b.reduce(0) { $0 | $1 } }) != 0 else { return nil }
        secret = Self.derive(shared.withUnsafeBytes { SymmetricKey(data: $0) }, "glide away pair v1", host + viewer)
        ringKey = Self.derive(secret, "ring")
        answerKey = Self.derive(secret, "answer")
    }

    /// No label is the start of another.
    private static func derive(_ ikm: SymmetricKey, _ label: String, _ context: Data = Data()) -> SymmetricKey {
        HKDF<SHA256>.deriveKey(inputKeyMaterial: ikm, info: Data(label.utf8) + context, outputByteCount: 32)
    }

    /// Where the host waits for this viewer, at the server `origin`. 32 bytes.
    public func box(at origin: String) -> Data {
        Self.derive(secret, "box", Data(origin.utf8)).withUnsafeBytes { Data($0) }
    }

    public func tunnel(viewer nV: Data, host nH: Data) -> TunnelKeys {
        func key(_ label: String) -> SymmetricKey {
            HKDF<SHA256>.deriveKey(inputKeyMaterial: secret, salt: nV + nH, info: Data(label.utf8), outputByteCount: 32)
        }
        return TunnelKeys(v2h: key("tunnel v2h"), h2v: key("tunnel h2v"))
    }

    public func sealRing(box: Data, viewer nV: Data, nonce: Data? = nil) -> Data {
        Self.seal(ringKey, Data([Self.version]) + nV, Data("ring".utf8) + box, nonce)
    }
    /// The viewer's random number.
    public func openRing(box: Data, _ sealed: Data) -> Data? {
        guard let p = Self.open(ringKey, sealed, Data("ring".utf8) + box), p.first == Self.version, p.count >= 17 else { return nil }
        return Data(p.dropFirst().prefix(Self.randomSize))
    }

    /// `nH` counts only with `.yes`.
    public func sealAnswer(box: Data, viewer nV: Data, _ status: Status, host nH: Data, nonce: Data? = nil) -> Data {
        let code: UInt8 = status == .yes ? 0 : status == .busy ? 1 : 2
        return Self.seal(answerKey, Data([Self.version, code]) + (status == .yes ? nH : Data(count: Self.randomSize)), Data("answer".utf8) + box + nV, nonce)
    }
    public func openAnswer(box: Data, viewer nV: Data, _ sealed: Data) -> (Status, host: Data)? {
        guard let p = Self.open(answerKey, sealed, Data("answer".utf8) + box + nV), p.first == Self.version, p.count >= 18 else { return nil }
        let b = Data(p)
        return (b[1] == 0 ? .yes : b[1] == 1 ? .busy : .notNow, Data(b[2..<18]))
    }

    private static func seal(_ key: SymmetricKey, _ plain: Data, _ aad: Data, _ nonce: Data?) -> Data {
        let n = nonce.map { try! ChaChaPoly.Nonce(data: $0) } ?? ChaChaPoly.Nonce()
        return try! ChaChaPoly.seal(plain, using: key, nonce: n, authenticating: aad).combined
    }
    private static func open(_ key: SymmetricKey, _ sealed: Data, _ aad: Data) -> Data? {
        guard (28...maxSealed).contains(sealed.count), let box = try? ChaChaPoly.SealedBox(combined: sealed) else { return nil }
        return try? ChaChaPoly.open(box, using: key, authenticating: aad)
    }
}
