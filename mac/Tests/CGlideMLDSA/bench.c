// Release builds only. On Windows link with a 64 KiB stack reserve.
#ifndef _WIN32
#define _POSIX_C_SOURCE 200809L
#include <pthread.h>
#include <time.h>
#else
#include <windows.h>
#endif
#include "CGlideMLDSA.h"
#include <stdio.h>
#include <stdlib.h>

static double now_ms(void) {
#ifdef _WIN32
    LARGE_INTEGER ticks, hz;
    QueryPerformanceFrequency(&hz);
    QueryPerformanceCounter(&ticks);
    return 1000.0 * ticks.QuadPart / hz.QuadPart;
#else
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return 1000.0 * t.tv_sec + t.tv_nsec / 1e6;
#endif
}

static int compare(const void *a, const void *b) {
    double x = *(const double *)a, y = *(const double *)b;
    return (x > y) - (x < y);
}

static double samples[500];
static void *measure(void *unused) {
    (void)unused;
    unsigned char pk[GLIDE_MLDSA65_PUBLIC_KEY_SIZE], sig[GLIDE_MLDSA65_SIGNATURE_SIZE];
    unsigned char seed[GLIDE_MLDSA65_SEED_SIZE] = {0};
    unsigned char msg[161] = {0};
    const char ctx[] = "glide identity v1 viewer";
    for (int i = 0; i < 500; ++i) {
        // Distinct public test seeds, independent of the signing RNG.
        seed[0] = (unsigned char)i;
        seed[1] = (unsigned char)(i >> 8);
        double start = now_ms();
        GlideMLDSA65Key *key = glide_mldsa65_create(pk, sizeof(pk), seed, sizeof(seed));
        int ok = key && glide_mldsa65_sign(key, msg, sizeof(msg), ctx, sizeof(ctx)-1, sig, sizeof(sig))
            && glide_mldsa65_verify(pk, sizeof(pk), msg, sizeof(msg), ctx, sizeof(ctx)-1, sig, sizeof(sig));
        glide_mldsa65_destroy(key);
        if (!ok) exit(1);
        samples[i] = now_ms() - start;
    }
    return NULL;
}

int main(void) {
#ifdef _WIN32
    measure(NULL);
#else
    pthread_attr_t attr;
    pthread_t thread;
    if (pthread_attr_init(&attr) || pthread_attr_setstacksize(&attr, 65536) ||
        pthread_create(&thread, &attr, measure, NULL) || pthread_join(thread, NULL)) return 1;
    pthread_attr_destroy(&attr);
#endif
    qsort(samples, 500, sizeof(double), compare);
    double median = (samples[249] + samples[250]) / 2;
    printf("create + sign + verify, 64 KiB stack, n=500, p50 %.3f ms, p99 %.3f ms, max %.3f ms\n",
           median, samples[494], samples[499]);
    return median > 50;
}
