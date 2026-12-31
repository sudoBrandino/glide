#ifndef C_GLIDE_MLKEM_H
#define C_GLIDE_MLKEM_H

#define GLIDE_MLKEM_PUBLIC_KEY_SIZE 1184
#define GLIDE_MLKEM_CIPHERTEXT_SIZE 1088
#define GLIDE_MLKEM_SHARED_SECRET_SIZE 32
#define GLIDE_MLKEM_SEED_SIZE 64

typedef struct GlideMLKEMPrivateKey GlideMLKEMPrivateKey;

// All buffers are disjoint and of the exact sizes above. A non-null seed is
// accepted only in debug builds, to replay public test vectors.
GlideMLKEMPrivateKey *glide_mlkem_generate(void *public_key, const void *test_seed);
void glide_mlkem_destroy(GlideMLKEMPrivateKey *key);
int glide_mlkem_encapsulate(void *ciphertext, void *secret, const void *public_key);
int glide_mlkem_decapsulate(void *secret, const void *ciphertext, const GlideMLKEMPrivateKey *key);

#endif
