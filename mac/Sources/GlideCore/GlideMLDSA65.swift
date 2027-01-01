import CGlideMLDSA
import Foundation

/// Pure ML-DSA-65. Copies of the reference share one opaque key allocation.
package final class GlideMLDSA65 {
    package static let publicKeySize = Int(GLIDE_MLDSA65_PUBLIC_KEY_SIZE)
    package static let signatureSize = Int(GLIDE_MLDSA65_SIGNATURE_SIZE)
    enum Failure: Error { case invalidInput, creation, signing }

    private let handle: OpaquePointer
    let publicKey: Data

    convenience init() throws {
        try self.init(input: nil)
    }

    /// The caller supplies exclusive mutable storage. Consume and wipe it in place,
    /// even on malformed input. Never turn the seed into a Data or Array here.
    convenience init(consuming seed: UnsafeMutableRawBufferPointer) throws {
        defer { glide_mldsa65_wipe(seed.baseAddress, seed.count) }
        guard seed.count == Int(GLIDE_MLDSA65_SEED_SIZE) else { throw Failure.invalidInput }
        try self.init(input: UnsafeRawBufferPointer(seed))
    }

    private init(input: UnsafeRawBufferPointer?) throws {
        var key = Data(count: Self.publicKeySize)
        guard let result = key.withUnsafeMutableBytes({
            glide_mldsa65_create($0.baseAddress, $0.count, input?.baseAddress, input?.count ?? 0)
        }) else { throw Failure.creation }
        handle = result
        publicKey = key
    }

    deinit { glide_mldsa65_destroy(handle) }

    func sign(_ message: Data, context: Data) throws -> Data {
        guard context.count <= 255 else { throw Failure.invalidInput }
        var signature = Data(count: Self.signatureSize)
        let ok = signature.withUnsafeMutableBytes { sig in
            message.withUnsafeBytes { bytes in
                context.withUnsafeBytes { ctx in
                    Self.disjoint([bytes, ctx]) && withExtendedLifetime(self) {
                        glide_mldsa65_sign(handle, bytes.baseAddress, bytes.count, ctx.baseAddress,
                                           ctx.count, sig.baseAddress, sig.count) == 1
                    }
                }
            }
        }
        guard ok else { throw Failure.signing }
        return signature
    }

    package static func verify(publicKey: Data, message: Data, context: Data, signature: Data) -> Bool {
        guard publicKey.count == publicKeySize, signature.count == signatureSize, context.count <= 255 else { return false }
        return publicKey.withUnsafeBytes { key in
            message.withUnsafeBytes { bytes in
                context.withUnsafeBytes { ctx in
                    signature.withUnsafeBytes { sig in
                        disjoint([key, bytes, ctx, sig]) &&
                            glide_mldsa65_verify(key.baseAddress, key.count, bytes.baseAddress, bytes.count,
                                                 ctx.baseAddress, ctx.count, sig.baseAddress, sig.count) == 1
                    }
                }
            }
        }
    }

    // Data slices may share a backing allocation. The C API needs disjoint buffers.
    private static func disjoint(_ buffers: [UnsafeRawBufferPointer]) -> Bool {
        for (i, a) in buffers.enumerated() where !a.isEmpty {
            let start = UInt(bitPattern: a.baseAddress)
            for b in buffers.prefix(i) where !b.isEmpty {
                let other = UInt(bitPattern: b.baseAddress)
                if start < other + UInt(b.count) && other < start + UInt(a.count) { return false }
            }
        }
        return true
    }
}
