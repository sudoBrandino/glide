import CryptoKit
import Foundation
import GlideCore
import Security

/// This device's key. Paired computers know it by its public half. It is in the Keychain of this device only:
/// never in a backup, never in iCloud.
enum Identity {
    struct Failure: LocalizedError {
        var status: OSStatus
        var errorDescription: String? { "The Keychain doesn't give out this device's key (\(status))." }
    }

    private static var query: [CFString: Any] {
        [kSecClass: kSecClassGenericPassword, kSecAttrService: "dev.getglide.ios.identity", kSecAttrAccount: "x25519"]
    }

    /// The key; made on the first start. A key that can't be read is an error and never replaced: with a new one,
    /// every computer would have to be paired again.
    static func load() throws -> Curve25519.KeyAgreement.PrivateKey {
        var q = query
        q[kSecReturnData] = true
        var item: CFTypeRef?
        let st = SecItemCopyMatching(q as CFDictionary, &item)
        if st == errSecSuccess, let d = item as? Data {
            let key = try Curve25519.KeyAgreement.PrivateKey(rawRepresentation: d)
            SessionProofs.prepareViewer(x: key.publicKey.rawRepresentation, new: false, log: viewerLog)
            return key
        }
        guard st == errSecItemNotFound else { throw Failure(status: st) }
        let key = Curve25519.KeyAgreement.PrivateKey()
        var new = query
        new[kSecValueData] = key.rawRepresentation
        new[kSecAttrAccessible] = kSecAttrAccessibleWhenUnlockedThisDeviceOnly
        let added = SecItemAdd(new as CFDictionary, nil)
        guard added == errSecSuccess else { throw Failure(status: added) }
        SessionProofs.prepareViewer(x: key.publicKey.rawRepresentation, new: true, log: viewerLog)
        return key
    }
}
