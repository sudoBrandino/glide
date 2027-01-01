#ifndef C_GLIDE_MLDSA_H
#define C_GLIDE_MLDSA_H

#include <stddef.h>

#define GLIDE_MLDSA65_SEED_SIZE 32
#define GLIDE_MLDSA65_PUBLIC_KEY_SIZE 1952
#define GLIDE_MLDSA65_SIGNATURE_SIZE 3309

typedef struct GlideMLDSA65Key GlideMLDSA65Key;

// Borrow exactly 32 seed bytes. The seed and public key output must not overlap.
// The caller wipes the input, including on error. Returns NULL on failure,
// including failure of the randomized sign-and-verify test.
GlideMLDSA65Key *glide_mldsa65_create(void *public_key, size_t public_key_size,
                                     const void *seed, size_t seed_size);
void glide_mldsa65_destroy(GlideMLDSA65Key *key);
void glide_mldsa65_wipe(void *bytes, size_t size);

// Same disjoint buffer requirements as verify. Returns 1 only after
// verifying the randomized signature against the key's own public half.
int glide_mldsa65_sign(const GlideMLDSA65Key *key,
                       const void *message, size_t message_size,
                       const void *context, size_t context_size,
                       void *signature, size_t signature_size);

// Pure ML-DSA-65. Returns 1 for a valid signature and 0 otherwise.
// Supply disjoint buffers with their byte counts. An empty message or
// context may be NULL. The context is at most 255 bytes.
int glide_mldsa65_verify(const void *public_key, size_t public_key_size,
                         const void *message, size_t message_size,
                         const void *context, size_t context_size,
                         const void *signature, size_t signature_size);

#endif
