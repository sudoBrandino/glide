# Glide's ML-DSA-65 verifier

Compile only `GlideMLDSA.c` as C11 with `include/` and `mldsa/` on the
header search path. It includes the upstream single compilation unit,
with portable C arithmetic and FIPS 202. The wrapper disables key
generation, signing and randomized APIs. No native backends are needed.
The Mac package includes this target. The iPhone and iPad Kit omits it.

The only exported function is
[`glide_mldsa65_verify`](include/CGlideMLDSA.h). Give it four disjoint
buffers, each followed by its length in bytes (`size_t`), in this order:

1. Public key (1,952 bytes)
2. Message (the original bytes for pure ML-DSA)
3. Context (0 to 255 bytes)
4. Signature (3,309 bytes)

The result is 1 for a valid signature and 0 for every other result.
The wrapper checks both fixed lengths before calling the upstream
function, which takes no lengths for those two buffers.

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
[`tools/licenses/mldsa-native.txt`](../../../../tools/licenses/mldsa-native.txt)
and run `python3 tools/third_party.py` after an update. Check
[advisories and releases](../../../../docs/RELEASING.md#desktop-and-ios-checks)
before updating the provider or releasing Glide.

## Tests

[`docs/mldsa65-wycheproof.json`](../../../../docs/mldsa65-wycheproof.json)
is the unmodified [C2SP Wycheproof ML-DSA-65 verification file](https://github.com/C2SP/wycheproof/blob/cb2308fa39a7451e03405ef4796d62dc9924d82d/testvectors_v1/mldsa_65_verify_test.json)
under the [Apache License 2.0](../../../../tools/licenses/Apache-2.0.txt).
Its SHA-256 is `1ca235f61928421a173a171780beb00264ae9155dc33c52a11e1766cc7979034`.
The file is for tests only.

From the repository root, run `python3 mac/Tests/CGlideMLDSA/check.py`
with Clang and the address and undefined behaviour sanitizers. It tests
all 210 cases through the exported function, with exact allocations,
additional short and long buffers and missing pointers. The Mac
`glide-selftest` also checks these cases and the reference update lists
and key proofs through Swift.
