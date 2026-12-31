#include "CGlideMLKEM.h"
#include <stdint.h>
#include <stdlib.h>
#ifdef __APPLE__
#include <Security/SecRandom.h>
#else
#include <unistd.h>
#endif

// mlkem-native checks this callback's status and clears its temporary buffers.
#define MLK_CONFIG_CUSTOM_RANDOMBYTES
static int mlk_randombytes(uint8_t *bytes, size_t count) {
#ifdef __APPLE__
    return SecRandomCopyBytes(kSecRandomDefault, count, bytes);
#else
    return getentropy(bytes, count);
#endif
}

#define MLK_CONFIG_PARAMETER_SET 768
#define MLK_CONFIG_NAMESPACE_PREFIX glide768
#define MLK_CONFIG_INTERNAL_API_QUALIFIER static
#define MLK_CONFIG_EXTERNAL_API_QUALIFIER static
#include "mlkem/mlkem_native.h"

_Static_assert(GLIDE_MLKEM_PUBLIC_KEY_SIZE == MLKEM768_PUBLICKEYBYTES, "public key size");
_Static_assert(GLIDE_MLKEM_CIPHERTEXT_SIZE == MLKEM768_CIPHERTEXTBYTES, "ciphertext size");
_Static_assert(GLIDE_MLKEM_SHARED_SECRET_SIZE == MLKEM768_BYTES, "shared secret size");
_Static_assert(GLIDE_MLKEM_SEED_SIZE == 2 * MLKEM768_SYMBYTES, "seed size");

struct GlideMLKEMPrivateKey {
    uint8_t bytes[MLKEM768_SECRETKEYBYTES];
};

// The upstream single compilation unit keeps even the raw-key API file-local.
#include "mlkem/mlkem_native.c"

void glide_mlkem_destroy(GlideMLKEMPrivateKey *key) {
    mlk_zeroize(key, sizeof(*key));
    free(key);
}

GlideMLKEMPrivateKey *glide_mlkem_generate(void *public_key, const void *test_seed) {
    GlideMLKEMPrivateKey *key = malloc(sizeof(*key));
    if (!key) return NULL;

    int status;
    if (!test_seed) {
        status = glide768_keypair(public_key, key->bytes);
    } else {
#if DEBUG
        status = glide768_keypair_derand(public_key, key->bytes, test_seed);
#else
        status = -1;
#endif
    }
    if (status != 0) {
        glide_mlkem_destroy(key);
        return NULL;
    }
    return key;
}

int glide_mlkem_encapsulate(void *ciphertext, void *secret, const void *public_key) {
    return glide768_enc(ciphertext, secret, public_key);
}

int glide_mlkem_decapsulate(void *secret, const void *ciphertext, const GlideMLKEMPrivateKey *key) {
    return glide768_dec(secret, ciphertext, key->bytes);
}
