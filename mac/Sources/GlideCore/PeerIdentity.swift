import CryptoKit
import Foundation

/// One paired X25519 key, across all its addresses in this role (§2.8).
public struct PeerIdentity: Equatable, Sendable {
    public let mldsa65: Data
    public let required: Bool
}

/// A different container needs a new field name. Keep paired values intact,
/// including damaged or newer entries. Only validate the peer being looked up.
package struct IdentityKeys: Codable, Equatable, Sendable {
    enum Failure: Error { case damagedEntry }

    private var entries: [String: ConfigFile.JSONValue] = [:]
    package var isEmpty: Bool { entries.isEmpty }

    private static func key(_ s: String) -> Data? {
        guard s.utf8.count == 64, s.allSatisfy({ $0.isASCII && $0.isHexDigit }) else { return nil }
        return Data(hex: s)
    }

    package init() {}

    package init(from decoder: Decoder) throws {
        entries = try [String: ConfigFile.JSONValue](from: decoder)
    }

    package func encode(to encoder: Encoder) throws {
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

    package mutating func remove(_ key: Data) {
        entries = entries.filter { Self.key($0.key) != key }
    }

    package mutating func keep(_ paired: Set<Data>) {
        entries = entries.filter { Self.key($0.key).map(paired.contains) == true }
    }

    mutating func learn(_ key: Data, publicKey: Data) throws -> Bool {
        guard publicKey.count == GlideMLDSA65.publicKeySize else { return false }
        return try learn(key, hash: Data(SHA256.hash(data: publicKey)))
    }

    mutating func learn(_ key: Data, hash: Data) throws -> Bool {
        guard try read(key) == nil, key.count == 32, hash.count == 32 else { return false }
        entries[key.hex] = .object(["mldsa65": .string(hash.hex), "required": .bool(false)])
        return true
    }
}

package protocol IdentityConfig: Codable {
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

struct PeerSnapshot {
    let paired: Bool
    let entry: PeerIdentity?
    let save: (Data, () -> Bool) throws -> Bool
}

extension IdentityConfig {
    /// All pairing writes replace the file. Holding it open prevents inode reuse,
    /// even after a second pairing with identical keys, names and timestamps.
    /// An unrelated edit can cost us one opportunity to learn, which is harmless.
    static func snapshot(for key: Data, at url: URL, paired: @escaping (Self, Data) -> Bool) throws -> PeerSnapshot {
        let file = try FileHandle(forReadingFrom: url)
        let config = try JSONDecoder().decode(Self.self, from: file.readToEnd() ?? Data())
        let known = paired(config, key)
        let entry = known ? try config.identityKeys.read(key) : nil
        return PeerSnapshot(paired: known, entry: entry) { hash, active in
            guard known, entry == nil, active() else { return false }
            return try ConfigFile.tryUpdate(url, active: active) { (current: inout Self) in
                var original = stat(), now = stat()
                guard fstat(file.fileDescriptor, &original) == 0, stat(url.path, &now) == 0,
                      original.st_ino == now.st_ino, original.st_dev == now.st_dev,
                      paired(current, key), active() else { return false }
                return try current.identityKeys.learn(key, hash: hash)
            }
        }
    }
}
