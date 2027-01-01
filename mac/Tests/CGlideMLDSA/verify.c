// check.py supplies the four lengths and writes the buffers in order to stdin.
// Exact allocations put the first byte beyond each buffer in ASan's red zone.
#include "CGlideMLDSA.h"
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

int main(int argc, char **argv) {
    if (argc != 6) return 2;
    size_t size[4];
    void *buf[4];
    for (int i = 0; i < 4; i++) {
        size[i] = strtoul(argv[i + 2], NULL, 10);
        buf[i] = size[i] ? malloc(size[i]) : NULL;
        if (size[i] && (!buf[i] || fread(buf[i], 1, size[i], stdin) != size[i])) return 2;
    }
    if (getchar() != EOF) return 2;
    if (!strcmp(argv[1], "sign")) {
        unsigned char pk[1952], sig[3309];
        GlideMLDSA65Key *key = glide_mldsa65_create(pk, sizeof(pk), buf[0], size[0]);
        glide_mldsa65_wipe(buf[0], size[0]);
        int ok = key && glide_mldsa65_sign(key, buf[1], size[1], buf[2], size[2], sig, sizeof(sig));
        glide_mldsa65_destroy(key);
        for (int i = 0; i < 4; i++) free(buf[i]);
        return !(ok && fwrite(sig, 1, sizeof(sig), stdout) == sizeof(sig));
    }
    int valid = glide_mldsa65_verify(buf[0], size[0], buf[1], size[1], buf[2], size[2], buf[3], size[3]);
    int failed = valid != atoi(argv[1]);
    for (int i = 0; i < 4; i++) {
        void *saved = buf[i];
        buf[i] = NULL;
        if (size[i] && glide_mldsa65_verify(buf[0], size[0], buf[1], size[1], buf[2], size[2], buf[3], size[3])) {
            failed = 1;
        }
        buf[i] = saved;
    }
    for (int i = 0; i < 4; i++) free(buf[i]);
    return failed;
}
