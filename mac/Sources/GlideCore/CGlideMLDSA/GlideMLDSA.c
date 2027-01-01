#if defined(__linux__) && !defined(_DEFAULT_SOURCE)
#define _DEFAULT_SOURCE
#endif
#include "CGlideMLDSA.h"
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#ifdef _WIN32
#include <windows.h>
#include <bcrypt.h>
#elif defined(__APPLE__)
#include <Security/SecRandom.h>
#else
#include <unistd.h>
#endif

#define MLD_CONFIG_CUSTOM_RANDOMBYTES
static int mld_randombytes(uint8_t *out, size_t size) {
    if (size != 32) return -1;
#ifdef _WIN32
    return BCryptGenRandom(NULL, out, (ULONG)size, BCRYPT_USE_SYSTEM_PREFERRED_RNG);
#elif defined(__APPLE__)
    return SecRandomCopyBytes(kSecRandomDefault, size, out);
#else
    return getentropy(out, size);
#endif
}

#define MLD_CONFIG_PARAMETER_SET 65
#define MLD_CONFIG_NAMESPACE_PREFIX glide65
#define MLD_CONFIG_REDUCE_RAM
#define MLD_CONFIG_INTERNAL_API_QUALIFIER static
#define MLD_CONFIG_EXTERNAL_API_QUALIFIER static inline
#include "mldsa/mldsa_native.h"

_Static_assert(GLIDE_MLDSA65_PUBLIC_KEY_SIZE == MLDSA65_PUBLICKEYBYTES, "public key size");
_Static_assert(GLIDE_MLDSA65_SIGNATURE_SIZE == MLDSA65_BYTES, "signature size");

_Static_assert(GLIDE_MLDSA65_SEED_SIZE == MLDSA65_SEEDBYTES, "seed size");
_Static_assert(MLDSA65_SECRETKEYBYTES == 4032, "expanded key size");

struct GlideMLDSA65Key {
    uint8_t secret[MLDSA65_SECRETKEYBYTES];
    uint8_t public_key[MLDSA65_PUBLICKEYBYTES];
};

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

void glide_mldsa65_wipe(void *bytes, size_t size) {
    if (bytes && size) mld_zeroize(bytes, size);
}

void glide_mldsa65_destroy(GlideMLDSA65Key *key) {
    if (!key) return;
    mld_zeroize(key, sizeof(*key));
    free(key);
}

int glide_mldsa65_sign(const GlideMLDSA65Key *key,
                       const void *message, size_t message_size,
                       const void *context, size_t context_size,
                       void *signature, size_t signature_size) {
    if (!key || !signature || signature_size != GLIDE_MLDSA65_SIGNATURE_SIZE ||
        (!message && message_size) || (!context && context_size) || context_size > 255) {
        return 0;
    }
    if (glide65_signature(signature, message, message_size, context, context_size, key->secret) != 0 ||
        glide65_verify(signature, message, message_size, context, context_size, key->public_key) != 0) {
        mld_zeroize(signature, signature_size);
        return 0;
    }
    return 1;
}

GlideMLDSA65Key *glide_mldsa65_create(void *public_key, size_t public_key_size,
                                     const void *seed, size_t seed_size) {
    if (!public_key || public_key_size != GLIDE_MLDSA65_PUBLIC_KEY_SIZE ||
        seed_size != (seed ? GLIDE_MLDSA65_SEED_SIZE : 0)) {
        return NULL;
    }
    GlideMLDSA65Key *key = malloc(sizeof(*key));
    if (!key) return NULL;
    int status = seed ? glide65_keypair_internal(key->public_key, key->secret, seed)
                      : glide65_keypair(key->public_key, key->secret);
    static const uint8_t check[] = "Glide ML-DSA-65 key check";
    uint8_t signature[GLIDE_MLDSA65_SIGNATURE_SIZE];
    if (status != 0 || !glide_mldsa65_sign(key, check, sizeof(check) - 1, NULL, 0,
                                           signature, sizeof(signature))) {
        glide_mldsa65_destroy(key);
        return NULL;
    }
    memcpy(public_key, key->public_key, public_key_size);
    return key;
}
