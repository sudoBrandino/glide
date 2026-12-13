import CryptoKit
import Foundation

/// Proof of possession of the device key on enrollment (docs/ENTERPRISE.md §5.1). The device key
/// is X25519 and can't sign, so the proof is a MAC keyed by a Diffie-Hellman with the challenge's
/// ephemeral server key (`POST /v1/enroll/challenge`):
///
///     shared = X25519(device_private, server_public_key)        (all zeros: refused)
///     info   = "glide-enroll-pop-v1\n" + origin + "\n" + challenge_id + "\n" + kind + "\n"
///              + public_key + "\n" + server_public_key           (keys as 64 lowercase hex)
///     key    = HKDF-SHA256(ikm = shared, salt = "glide-enroll-pop-v1", info, 32 bytes)
///     mac    = hex(HMAC-SHA256(key, info))
///
/// `origin` is the CloudURL as `scheme://host[:port]` (default port left out), so a proof made for
/// one service can't be relayed to another. The Windows client has the same code
/// (windows/src/cloud/enroll.rs `proof_mac`) and both are checked against glide-cloud's vectors.
public enum EnrollmentProof {
    public static let label = "glide-enroll-pop-v1"

    public enum Failure: Error, Equatable, CustomStringConvertible {
        case malformedChallenge, badServerKey, unusableServerKey
        public var description: String {
            switch self {
            case .malformedChallenge: return "the challenge id is malformed"
            case .badServerKey: return "the server key is not 64 hexadecimal characters"
            case .unusableServerKey: return "the server key is not usable"
            }
        }
    }

    /// `url` (a CloudURL) in URL.origin form: lowercase scheme and host, the port only when it
    /// isn't the scheme's default, IPv6 hosts in brackets.
    public static func origin(of url: URL) -> String {
        let c = URLComponents(url: url, resolvingAgainstBaseURL: false)
        let scheme = (c?.scheme ?? url.scheme ?? "").lowercased()
        var host = (c?.percentEncodedHost ?? url.host ?? "").lowercased()
        if host.hasPrefix("["), host.hasSuffix("]") { host = String(host.dropFirst().dropLast()) }
        if host.contains(":") { host = "[\(host)]" }
        let defaultPort = scheme == "https" ? 443 : scheme == "http" ? 80 : nil
        if let p = c?.port ?? url.port, p != defaultPort { return "\(scheme)://\(host):\(p)" }
        return "\(scheme)://\(host)"
    }

    public static func transcript(origin: String, challengeId: String, kind: String, publicKey: String, serverPublicKey: String) -> String {
        [label, origin, challengeId, kind, publicKey, serverPublicKey].joined(separator: "\n")
    }

    /// The proof MAC (64 lowercase hex) for this identity and challenge.
    public static func mac(identity: Curve25519.KeyAgreement.PrivateKey, origin: String, challengeId: String, kind: String,
                           serverPublicKey: String) throws -> String {
        guard !challengeId.isEmpty, challengeId.utf8.count <= 64,
              challengeId.unicodeScalars.allSatisfy({ $0.isASCII && (CharacterSet.alphanumerics.contains($0) || $0 == "_") })
        else { throw Failure.malformedChallenge }
        let serverHex = serverPublicKey.lowercased()
        guard serverHex.utf8.count == 64, serverHex.unicodeScalars.allSatisfy({ "0123456789abcdef".unicodeScalars.contains($0) }),
              let serverRaw = Data(hex: serverHex)
        else { throw Failure.badServerKey }
        let shared: SharedSecret
        do {
            shared = try identity.sharedSecretFromKeyAgreement(with: Curve25519.KeyAgreement.PublicKey(rawRepresentation: serverRaw))
        } catch { throw Failure.unusableServerKey }
        // A low-order server key gives a secret anyone can compute: no proof over it.
        guard shared.withUnsafeBytes({ $0.contains { $0 != 0 } }) else { throw Failure.unusableServerKey }
        let info = Data(transcript(origin: origin, challengeId: challengeId, kind: kind,
                                   publicKey: identity.publicKey.rawRepresentation.hex, serverPublicKey: serverHex).utf8)
        let key = shared.hkdfDerivedSymmetricKey(using: SHA256.self, salt: Data(label.utf8), sharedInfo: info, outputByteCount: 32)
        return Data(HMAC<SHA256>.authenticationCode(for: info, using: key)).hex
    }
}
