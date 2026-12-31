# Glide's ML-KEM-768 provider

The Mac package and iOS Kit both compile `GlideMLKEM.c`. The Kit reaches
this directory through its existing GlideCore link. CryptoKit's
[MLKEM768](https://developer.apple.com/documentation/cryptokit/mlkem768)
requires macOS 26 or iOS 26 and Swift Crypto forwards to CryptoKit on Apple
platforms. This target keeps Glide's existing macOS 15 and iOS 17 floors.

The [mlkem-native v2.1.0](https://github.com/pq-code-package/mlkem-native/tree/4d69d6b0358e678e3a694ea1bb8404a41770f68e)
sources in `mlkem/` are unmodified. The upstream single compilation unit
includes the portable C implementation and FIPS 202. The build omits both
optional native backends. Only the four functions in `include/CGlideMLKEM.h`
are exported. Apple builds use Security.framework's SecRandomCopyBytes and
Linux tests use getentropy. The debug-only seed input replays public vectors.

The release maintainer [checks upstream advisories](../../../../docs/RELEASING.md#desktop-and-ios-checks)
before every release and provider update.

The [upstream archive](https://codeload.github.com/pq-code-package/mlkem-native/tar.gz/4d69d6b0358e678e3a694ea1bb8404a41770f68e)
used for verification has SHA-256
`679a75ea434f5fde5bbb5ff6e08a17bda13d7bfbb0b89220c0a721b6832b70b7`.
To reproduce the import, copy the upstream root LICENSE into `mlkem/` along
with these files, retaining the paths relative to the upstream root.

```text
mlkem/mlkem_native.c
mlkem/mlkem_native.h
mlkem/mlkem_native_config.h
mlkem/src/*.{c,h,inc}
mlkem/src/fips202/*.{c,h}
```

Glide uses the MIT option. The license text for the app is in
`ios/Glide/mlkem-native-LICENSE.txt`. When updating, check the license and
copyright lines, verify the imported files against the pinned upstream
commit and run `swift test --filter GlideMLKEM768Tests` in `ios/Kit`.
