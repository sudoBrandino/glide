import CryptoKit
import Foundation

/// One paired X25519 key, across all its addresses in this role (§2.8).
public struct PeerIdentity: Equatable, Sendable {
    public let mldsa65: Data
    public let required: Bool
}

/// Keep each original JSON object alongside its checked values so that updating
/// another computer never drops a field written by a newer version.
struct IdentityKeys: Codable, Equatable, Sendable {
    private struct Entry: Equatable, Sendable {
        let spelling: String
        let fields: [String: ConfigFile.JSONValue]
        let identity: PeerIdentity
    }
    private var entries: [Data: Entry] = [:]
    var isEmpty: Bool { entries.isEmpty }

    init() {}

    init(from decoder: Decoder) throws {
        func key(_ s: String) -> Data? {
            guard s.utf8.count == 64, s.allSatisfy({ $0.isASCII && $0.isHexDigit }) else { return nil }
            return Data(hex: s)
        }
        let raw = try [String: [String: ConfigFile.JSONValue]](from: decoder)
        for (s, fields) in raw {
            guard let x = key(s), entries[x] == nil,
                  case let .string(digest) = fields["mldsa65"], let hash = key(digest),
                  case let .bool(required) = fields["required"] else {
                throw DecodingError.dataCorrupted(.init(codingPath: decoder.codingPath, debugDescription: "invalid identityKeys entry"))
            }
            entries[x] = Entry(spelling: s, fields: fields, identity: PeerIdentity(mldsa65: hash, required: required))
        }
    }

    func encode(to encoder: Encoder) throws {
        try Dictionary(uniqueKeysWithValues: entries.values.map { ($0.spelling, $0.fields) }).encode(to: encoder)
    }

    func read(_ key: Data) -> PeerIdentity? { entries[key]?.identity }
    mutating func remove(_ key: Data) { entries[key] = nil }
    mutating func keep(_ paired: Set<Data>) {
        guard !isEmpty else { return }
        entries = entries.filter { paired.contains($0.key) }
    }

    mutating func learn(_ key: Data, publicKey: Data) -> Bool {
        guard key.count == 32, publicKey.count == GlideMLDSA65.publicKeySize, entries[key] == nil else { return false }
        let hash = Data(SHA256.hash(data: publicKey))
        entries[key] = Entry(spelling: key.hex, fields: ["mldsa65": .string(hash.hex), "required": .bool(false)],
                             identity: PeerIdentity(mldsa65: hash, required: false))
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
            c.pairedKeys.contains(key) && c.identityKeys.learn(key, publicKey: publicKey)
        }
    }
}
