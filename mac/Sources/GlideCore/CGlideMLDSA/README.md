# Glide's ML-DSA-65 wrapper

Compile only `GlideMLDSA.c` as C11 with `include/` and `mldsa/` on the
header search path. It includes the upstream single compilation unit,
with portable C arithmetic and FIPS 202. Link Security on Apple platforms
and bcrypt on Windows. No native backends are needed.

## Keys and signatures

The [C interface](include/CGlideMLDSA.h) takes disjoint buffers and byte
counts. Pure ML-DSA signs the original message with a 0–255 byte context.
Public keys are 1,952 bytes and signatures are 3,309 bytes. The same verifier
checks update signatures. Creating or loading a key signs and checks a fixed
test message. Every sign verifies before returning success.

The wrapper uses BCryptGenRandom, SecRandomCopyBytes or getentropy. Any
failure, including in a key check, fails the operation. Only the test program
substitutes Wycheproof randomness. There is no fallback.

The caller owns and wipes a loaded 32-byte seed in place. C borrows it for
one call. The expanded 4,032-byte key lives in one opaque heap allocation,
wiped before free on both failed creation and destruction. The stack holds
the fresh seed, key expansion inputs, random signing input, hash states and
polynomial scratch space. Upstream wipes its temporary buffers. The local
check signature and public data need no erasure. This does not guarantee
erasure of compiler spills, registers or copies made by a caller.

## Stack and latency

Keep `MLD_CONFIG_REDUCE_RAM`. On a Linux Xeon E5-2660 v3 (GCC -O3),
500 fresh key creations, each with its self-test, a 161-byte sign including
local verification and one further verification, took 8.38 ms at p99 on a
64 KiB thread stack. Without the option p99 was 5.29 ms on a 128 KiB stack
and GCC reported a 68,160-byte signing frame. The smaller build leaves
more room for callers. CI runs [bench.c](../../../Tests/CGlideMLDSA/bench.c)
with a 64 KiB stack limit and a 50 ms p99 limit. This is a stack bound,
not an exact high-water mark. Repeat on an old PC and the oldest supported
iPhone before relying on that timing.

## Source and license

The [mldsa-native v2.1.0 archive](https://codeload.github.com/pq-code-package/mldsa-native/tar.gz/c9999d77599a9f0f0281ad745ad59a83f177b22c)
has SHA-256 `188ab60e397777464eea17f718be9474f6c72c8f0902ca8b4c66ee94b15494f3`.
Copy its root LICENSE into `mldsa/` and these files unchanged, keeping
their paths relative to the archive root.

```text
mldsa/mldsa_native.c
mldsa/mldsa_native.h
mldsa/mldsa_native_config.h
mldsa/src/*.{c,h,inc}
mldsa/src/fips202/*.{c,h}
```

Glide uses the MIT option. Copy the MIT block from LICENSE into
[`ios/Glide/mldsa-native-LICENSE.txt`](../../../../ios/Glide/mldsa-native-LICENSE.txt)
and run `python3 tools/third_party.py` after an update. Check
[advisories and releases](../../../../docs/RELEASING.md#desktop-and-ios-checks)
before updating the provider or releasing Glide.

## Tests

[`docs/mldsa65-wycheproof.json`](../../../../docs/mldsa65-wycheproof.json)
is the unmodified [C2SP Wycheproof ML-DSA-65 verification file](https://github.com/C2SP/wycheproof/blob/cb2308fa39a7451e03405ef4796d62dc9924d82d/testvectors_v1/mldsa_65_verify_test.json)
under the [Apache License 2.0](../../../../tools/licenses/Apache-2.0.txt).
Its SHA-256 is `1ca235f61928421a173a171780beb00264ae9155dc33c52a11e1766cc7979034`.
[The signing file](../../../../docs/mldsa65-sign-wycheproof.json) is the unmodified
[C2SP seed suite](https://github.com/C2SP/wycheproof/blob/cb2308fa39a7451e03405ef4796d62dc9924d82d/testvectors_v1/mldsa_65_sign_seed_test.json)
from the same revision and license. Its SHA-256 is
`e26b2bb9ab8d45ed570ba6828c7e40b6fa3e1545bb8bc2c449c77531760133e0`.
Both files are for tests only.

From the repository root, run `python3 mac/Tests/CGlideMLDSA/check.py`
with Clang and the address and undefined behaviour sanitizers. It tests
210 verification and 105 signing cases, including 17 internal cases
with a precomputed message representative. It checks lengths, missing
pointers, entropy failures and both directions with OpenSSL 3.5+ when
available. The Mac
`glide-selftest` also checks these cases and the reference update lists
and key proofs through Swift.
