import CGlideMLDSA
import Foundation

/// Pure ML-DSA-65 over the supplied bytes, including the caller's choice of context.
package enum UpdateSignature65 {
    package static let publicKeySize = Int(GLIDE_MLDSA65_PUBLIC_KEY_SIZE), signatureSize = Int(GLIDE_MLDSA65_SIGNATURE_SIZE)

    package static func verify(publicKey: Data, message: Data, context: Data, signature: Data) -> Bool {
        publicKey.withUnsafeBytes { key in
            message.withUnsafeBytes { bytes in
                context.withUnsafeBytes { ctx in
                    signature.withUnsafeBytes { sig in
                        glide_mldsa65_verify(key.baseAddress, key.count, bytes.baseAddress, bytes.count,
                                             ctx.baseAddress, ctx.count, sig.baseAddress, sig.count) == 1
                    }
                }
            }
        }
    }
}
