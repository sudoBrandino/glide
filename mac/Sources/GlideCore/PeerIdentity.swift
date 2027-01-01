import CryptoKit
import Foundation

/// One paired X25519 key, across all its addresses in this role (§2.8).
public struct PeerIdentity: Equatable, Sendable {
    public let mldsa65: Data
    public let required: Bool
}

/// A different container needs a new field name. Keep paired values intact,
/// including damaged or newer entries. Only validate the peer being looked up.
struct IdentityKeys: Codable, Equatable, Sendable {
    enum Failure: Error { case damagedEntry }

    private var entries: [String: ConfigFile.JSONValue] = [:]
    var isEmpty: Bool { entries.isEmpty }

    private static func key(_ s: String) -> Data? {
        guard s.utf8.count == 64, s.allSatisfy({ $0.isASCII && $0.isHexDigit }) else { return nil }
        return Data(hex: s)
    }

    init() {}

    init(from decoder: Decoder) throws {
        entries = try [String: ConfigFile.JSONValue](from: decoder)
    }

    func encode(to encoder: Encoder) throws {
        try entries.encode(to: encoder)
    }

    func read(_ key: Data) throws -> PeerIdentity? {
        var found: PeerIdentity?
        for (name, value) in entries where Self.key(name) == key {
            guard case let .object(fields) = value,
                  case let .string(digest) = fields["mldsa65"], let hash = Self.key(digest),
                  case let .bool(required) = fields["required"] else { throw Failure.damagedEntry }
            if let found, found.mldsa65 != hash { throw Failure.damagedEntry }
            found = PeerIdentity(mldsa65: hash, required: required || found?.required == true)
        }
        return found
    }

    mutating func remove(_ key: Data) {
        entries = entries.filter { Self.key($0.key) != key }
    }

    mutating func keep(_ paired: Set<Data>) {
        entries = entries.filter { Self.key($0.key).map(paired.contains) == true }
    }

    mutating func learn(_ key: Data, publicKey: Data) throws -> Bool {
        guard try read(key) == nil, key.count == 32, publicKey.count == GlideMLDSA65.publicKeySize else { return false }
        let hash = Data(SHA256.hash(data: publicKey))
        entries[key.hex] = .object(["mldsa65": .string(hash.hex), "required": .bool(false)])
        return true
    }
}

protocol IdentityConfig: Codable {
    var identityKeys: IdentityKeys { get set }
    var pairedKeys: Set<Data> { get }
}

extension IdentityConfig {
    /// Read fresh and propagate a damaged file, even if the app still has a cached pairing.
    static func peerIdentity(for key: Data, at url: URL) throws -> PeerIdentity? {
        try ConfigFile.read(Self.self, from: url)?.identityKeys.read(key)
    }

    /// Returns true only when the identity was saved. No deferred write on contention.
    static func tryLearnIdentity(for key: Data, publicKey: Data, at url: URL) throws -> Bool {
        try ConfigFile.tryUpdate(url) { (c: inout Self) in
            guard c.pairedKeys.contains(key) else { return false }
            return try c.identityKeys.learn(key, publicKey: publicKey)
        }
    }
}
