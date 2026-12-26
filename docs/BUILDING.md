# Building Glide from Source (Blood Rewrite)

On the `rewrite/blood` branch, the entire Glide repository — protocol core, UDP video engine, iOS ABI library, Away meeting-point server, host, viewer, verification tools, and website builder/server — is written in pure [Blood](https://github.com/anomalyco/blood) with no external package dependencies.

## Requirements

- **Blood toolchain:** `v0.0.24` or newer (`blood --version`)
- **LLVM:** `clang` / `lld` (or `lld-link` on Windows alongside MSVC Build Tools / Windows SDK)

Install Blood from the upstream release instructions at [github.com/anomalyco/blood](https://github.com/anomalyco/blood).

## Checking, Linting, and Testing

Run all workspace checks from the repository root (`workspace.blood`):

```sh
# Type-check all 8 packages
blood check

# Lint all 8 packages against blood-lint.json
blood lint

# Run all unit, integration, RFC vector, and live loopback TCP tests
blood test
```

To test a single package:

```sh
blood test pkg/core
blood test pkg/udp
blood test pkg/ios
blood test apps/meet
blood test apps/host
blood test apps/viewer
blood test apps/tools
blood test apps/site
```

## Building Native Executables

Build each executable into `target/bin/` (gitignored):

### macOS / Linux

```sh
mkdir -p target/bin
blood build glide.viewer.main -o target/bin/glide
blood build glide.host.main   -o target/bin/glide-host
blood build glide.meet.main   -o target/bin/glide-meet
blood build glide.tools.main  -o target/bin/glide-tools
blood build glide.site.main   -o target/bin/glide-site
```

### Windows (PowerShell)

```powershell
New-Item -ItemType Directory -Force target\bin | Out-Null
blood build glide.viewer.main -o target/bin/glide.exe
blood build glide.host.main   -o target/bin/glide-host.exe
blood build glide.meet.main   -o target/bin/glide-meet.exe
blood build glide.tools.main  -o target/bin/glide-tools.exe
blood build glide.site.main   -o target/bin/glide-site.exe
```

## Smoke Tests & Verification

```sh
# Verify all normative JSON vectors in docs/ + live TCP loopback pairing/video demo
./target/bin/glide-tools selftest

# Run protocol microbenchmarks (record AEAD, 64x32 TileDiff, UDP fragmentation/reassembly)
./target/bin/glide-tools bench 500

# Live loopback host + viewer session with HUD output
./target/bin/glide demo

# Probe pure-Blood host services
./target/bin/glide-host probe

# Initialize a meeting-point server config
./target/bin/glide-meet init https://meet.example.org --behind-proxy

# Build static website into site/dist/
./target/bin/glide-site build
```

## Extending OS-Native Service Layers

Platform-specific hardware boundaries are isolated behind Blood `service` declarations:

- **Host (`apps/host/services.blood`):** `DisplayCapture`, `VideoEncoder`, `InputInjector` (currently backed by pure-Blood `.Synthetic`, `.Software`, and `.Null` layers)
- **Viewer (`apps/viewer/services.blood`):** `VideoDecoder`, `CanvasPresenter` (currently backed by pure-Blood `.Software` and `.Headless` layers)
- **iOS (`pkg/ios/abi.blood`):** `@export("glide_ios_*")` C ABI entry points declared in `pkg/ios/package.blood`

Adding native OS layers (e.g., ScreenCaptureKit/VideoToolbox, Direct3D/Media Foundation, or PipeWire/VA-API) only requires implementing a new `layer` for the corresponding Blood `service` and selecting it in `provide { ... }`.
