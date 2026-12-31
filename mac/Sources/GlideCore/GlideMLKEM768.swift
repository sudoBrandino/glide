import CGlideMLKEM
import Foundation

/// FIPS 203 ML-KEM-768. The same provider serves Mac, iPhone, iPad and the Linux logic tests.
enum GlideMLKEM768 {
    static let publicKeySize = Int(GLIDE_MLKEM_PUBLIC_KEY_SIZE)
    static let ciphertextSize = Int(GLIDE_MLKEM_CIPHERTEXT_SIZE)
    static let sharedSecretSize = Int(GLIDE_MLKEM_SHARED_SECRET_SIZE)

    enum Failure: Error {
        case invalidLength, generation, encapsulation, decapsulation
    }

    /// Generate a fresh key for each exchange. Copies share a single opaque allocation.
    struct PrivateKey {
        private final class Storage {
            let handle: OpaquePointer
            init(_ handle: OpaquePointer) { self.handle = handle }
            deinit { glide_mlkem_destroy(handle) }
        }

        private let storage: Storage
        let publicKey: Data

        init() throws {
            try self.init(seed: nil)
        }

        #if DEBUG
        /// Public test vectors only. FIPS 203 encodes the seed as d || z.
        init(testSeed: Data) throws {
            guard testSeed.count == Int(GLIDE_MLKEM_SEED_SIZE) else { throw Failure.invalidLength }
            self = try testSeed.withUnsafeBytes { try Self(seed: $0.baseAddress) }
        }
        #endif

        private init(seed: UnsafeRawPointer?) throws {
            var key = Data(count: publicKeySize)
            guard let handle = key.withUnsafeMutableBytes({ glide_mlkem_generate($0.baseAddress, seed) }) else {
                throw Failure.generation
            }
            storage = Storage(handle)
            publicKey = key
        }

        /// A full-length invalid ciphertext yields a different secret (implicit rejection).
        /// The caller must authenticate the handshake before accepting the result.
        func decapsulate(_ ciphertext: Data) throws -> Data {
            guard ciphertext.count == ciphertextSize else { throw Failure.invalidLength }
            var secret = Data(count: sharedSecretSize)
            let status = secret.withUnsafeMutableBytes { output in
                ciphertext.withUnsafeBytes { input in
                    // The raw handle itself does not retain the allocation.
                    withExtendedLifetime(storage) {
                        glide_mlkem_decapsulate(output.baseAddress, input.baseAddress, storage.handle)
                    }
                }
            }
            guard status == 0 else { throw Failure.decapsulation }
            return secret
        }
    }

    static func encapsulate(_ publicKey: Data) throws -> (ciphertext: Data, sharedSecret: Data) {
        guard publicKey.count == publicKeySize else { throw Failure.invalidLength }
        var ciphertext = Data(count: ciphertextSize)
        var secret = Data(count: sharedSecretSize)
        let status = ciphertext.withUnsafeMutableBytes { encoded in
            secret.withUnsafeMutableBytes { output in
                publicKey.withUnsafeBytes { input in
                    glide_mlkem_encapsulate(encoded.baseAddress, output.baseAddress, input.baseAddress)
                }
            }
        }
        guard status == 0 else { throw Failure.encapsulation }
        return (ciphertext, secret)
    }
}
