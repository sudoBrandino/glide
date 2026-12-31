#ifndef C_GLIDE_MLDSA_H
#define C_GLIDE_MLDSA_H

#include <stddef.h>

#define GLIDE_MLDSA65_PUBLIC_KEY_SIZE 1952
#define GLIDE_MLDSA65_SIGNATURE_SIZE 3309

// Pure ML-DSA-65. Returns 1 for a valid signature and 0 otherwise.
// Supply disjoint buffers with their byte counts. An empty message or
// context may be NULL. The context is at most 255 bytes.
int glide_mldsa65_verify(const void *public_key, size_t public_key_size,
                         const void *message, size_t message_size,
                         const void *context, size_t context_size,
                         const void *signature, size_t signature_size);

#endif
