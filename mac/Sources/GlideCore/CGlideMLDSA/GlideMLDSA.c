#include "CGlideMLDSA.h"

#define MLD_CONFIG_PARAMETER_SET 65
#define MLD_CONFIG_NAMESPACE_PREFIX glide65
#define MLD_CONFIG_NO_KEYPAIR_API
#define MLD_CONFIG_NO_SIGN_API
#define MLD_CONFIG_NO_RANDOMIZED_API
#define MLD_CONFIG_INTERNAL_API_QUALIFIER static
#define MLD_CONFIG_EXTERNAL_API_QUALIFIER static inline
#include "mldsa/mldsa_native.h"

_Static_assert(GLIDE_MLDSA65_PUBLIC_KEY_SIZE == MLDSA65_PUBLICKEYBYTES, "public key size");
_Static_assert(GLIDE_MLDSA65_SIGNATURE_SIZE == MLDSA65_BYTES, "signature size");

#include "mldsa/mldsa_native.c"

int glide_mldsa65_verify(const void *public_key, size_t public_key_size,
                         const void *message, size_t message_size,
                         const void *context, size_t context_size,
                         const void *signature, size_t signature_size) {
    // The upstream API takes neither the public key nor the signature length.
    if (!public_key || public_key_size != GLIDE_MLDSA65_PUBLIC_KEY_SIZE ||
        !signature || signature_size != GLIDE_MLDSA65_SIGNATURE_SIZE ||
        (!message && message_size) || (!context && context_size) || context_size > 255) {
        return 0;
    }
    return glide65_verify(signature, message, message_size, context, context_size, public_key) == 0;
}
