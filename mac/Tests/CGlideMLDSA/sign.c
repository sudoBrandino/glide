// Only this test translation unit can substitute entropy or sign an external mu.
#define _DEFAULT_SOURCE
#include <assert.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#ifdef __APPLE__
#include <Security/SecRandom.h>
#define SecRandomCopyBytes(source, size, out) entropy(out, size)
#else
#include <unistd.h>
#define getentropy entropy
#endif

static uint8_t rnd[32];
static int fail_after = -1;
static int entropy(void *out, size_t size) {
    assert(size == sizeof(rnd));
    if (fail_after == 0) {
        memset(out, 42, size / 2); // partial fill followed by an error
        return -1;
    }
    if (fail_after > 0) fail_after--;
    memcpy(out, rnd, size);
    return 0;
}

#include "../../Sources/GlideCore/CGlideMLDSA/GlideMLDSA.c"

static void failures(void) {
    uint8_t seed[32] = {0}, pk[1952], sig[3309], zero[3309] = {0};
    assert(!glide_mldsa65_create(NULL, sizeof(pk), seed, 32));
    assert(!glide_mldsa65_create(pk, sizeof(pk)-1, seed, 32));
    assert(!glide_mldsa65_create(pk, sizeof(pk)+1, seed, 32));
    assert(!glide_mldsa65_create(pk, sizeof(pk), NULL, 32));
    fail_after = 1;
    assert(!glide_mldsa65_create(pk, sizeof(pk), NULL, 0)); // self-test
    assert(!glide_mldsa65_create(pk, sizeof(pk), NULL, 0)); // seed
    assert(!glide_mldsa65_create(pk, sizeof(pk), seed, 32)); // loaded key
    fail_after = -1;
    GlideMLDSA65Key *key = glide_mldsa65_create(pk, sizeof(pk), seed, 32);
    assert(key);
    assert(!glide_mldsa65_sign(NULL, NULL, 0, NULL, 0, sig, sizeof(sig)));
    assert(!glide_mldsa65_sign(key, NULL, 1, NULL, 0, sig, sizeof(sig)));
    assert(!glide_mldsa65_sign(key, NULL, 0, NULL, 1, sig, sizeof(sig)));
    assert(!glide_mldsa65_sign(key, NULL, 0, NULL, 0, NULL, sizeof(sig)));
    assert(!glide_mldsa65_sign(key, NULL, 0, NULL, 0, sig, sizeof(sig)-1));
    assert(!glide_mldsa65_sign(key, NULL, 0, NULL, 0, sig, sizeof(sig)+1));
    fail_after = 0;
    memset(sig, 42, sizeof(sig));
    assert(!glide_mldsa65_sign(key, NULL, 0, NULL, 0, sig, sizeof(sig)));
    assert(!memcmp(sig, zero, sizeof(sig)));
    fail_after = -1;
    key->public_key[0] ^= 1; // a signature that fails its local check must not escape
    assert(!glide_mldsa65_sign(key, NULL, 0, NULL, 0, sig, sizeof(sig)));
    assert(!memcmp(sig, zero, sizeof(sig)));
    glide_mldsa65_destroy(key);
}

static uint8_t *read_bytes(size_t n) {
    uint8_t *b = malloc(n ? n : 1);
    assert(b && fread(b, 1, n, stdin) == n);
    return b;
}

int main(int argc, char **argv) {
    if (argc == 1) {
        failures();
        return 0;
    }
    assert(argc == 6);
    int valid = atoi(argv[1]), internal = atoi(argv[2]);
    size_t n = atoi(argv[3]), m = atoi(argv[4]), c = atoi(argv[5]);
    uint8_t *seed = read_bytes(n), *msg = read_bytes(m), *ctx = read_bytes(c);
    uint8_t pk[1952], sig[3309];
    assert(fread(rnd, 1, sizeof(rnd), stdin) == sizeof(rnd) && getchar() == EOF);
    GlideMLDSA65Key *key = glide_mldsa65_create(pk, sizeof(pk), seed, n);
    glide_mldsa65_wipe(seed, n);
    free(seed);
    assert(!!key == (n == 32));
    if (internal) {
        assert(key && m == 64 && !c);
        assert(glide65_signature_internal(sig, msg, m, NULL, 0, rnd, key->secret, 1) == 0);
        assert(glide65_verify_internal(sig, msg, m, NULL, 0, pk, 1) == 0);
    } else {
        assert((key && glide_mldsa65_sign(key, msg, m, ctx, c, sig, sizeof(sig))) == valid);
    }
    if (valid) {
        fwrite(pk, 1, sizeof(pk), stdout);
        fwrite(sig, 1, sizeof(sig), stdout);
    }
    glide_mldsa65_destroy(key);
    free(msg);
    free(ctx);
    return 0;
}
